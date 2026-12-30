// SPDX-License-Identifier: GPL-3.0-only
//! OpenGP180 single-application updater. Only --flash opens a device, on macOS.
//! Supply the SHA-256 from the release or an independent gp180-pack check.
//! The digest identifies the selected BIN. It does not authenticate the author.
#[path = "gp180-update/e1.rs"]
mod e1;

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use opengp150::{
    firmware::{FirmwarePackage, parse_app_header},
    link::run_mode2_flash_sequence_checked,
    ota::sha256_hex,
    protocol::{
        CMD_MODE2_FW_BLOCK as BLOCK, CMD_MODE2_FW_CLOSE as ABORT, CMD_MODE2_FW_FINISH as FINISH,
        CMD_MODE2_FW_HEAD as HEAD, CMD_MODE2_FW_SPEC as SPEC, CMD_MODE2_FW_VERIFY as VERIFY,
        CMD_SESSION_OPEN as SESSION, ControlFrame, FRAME_SIZE_DEFAULT, MODE2_FW_BLOCK_SIZE, Packet,
        Parser, RxEvent, ack_sysex, build_syn_ack_sysex, build_syn_sysex, frames, lzo1x_compress,
        to_sysex, validate_mode2_step_reply,
    },
};
use opengp150_core::Device;
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
const GP: Device = Device::Gp180;
const BASE: u32 = 0x38000;
const BOOT: [u8; 8] = [0x70, 0x10, 12, 0, 0, 0, 0, 0];

struct Image {
    bytes: Vec<u8>,
    pkg: FirmwarePackage,
}

impl Image {
    fn checked(bytes: Vec<u8>, expected: &str) -> Result<Self> {
        if !(76..=e1::MAX_BIN).contains(&bytes.len())
            || expected.len() != 64
            || sha256_hex(&bytes) != expected
        {
            return Err("OpenGP180 BIN length or --sha256 mismatch".into());
        }
        // Bound all three raw length fields before the shared HTFW parser
        // allocates memory. This updater accepts a single application only.
        let raw_len = u32le(&bytes[36..]);
        if &bytes[..4] != b"HTFW"
            || bytes[6..8] != [1, 0]
            || u32le(&bytes[8..]) as usize != bytes.len()
            || &bytes[12..28] != b"GP-180\0\0\0\0\0\0\0\0\0\0"
            || bytes[28..36] != [b'V', 0, 1, 3, 3, 1, 1, 0]
            || bytes[40..56] != [0; 16]
            || !(40..=e1::MAX_RAW).contains(&(raw_len as usize))
            || u32le(&bytes[68..]) != raw_len
            || u32le(&bytes[72..]) != raw_len
        {
            return Err("expected a single-region OpenGP180 HTFW header".into());
        }
        let pkg = FirmwarePackage::parse(&bytes)?;
        let [r] = pkg.regions.as_slice() else {
            return Err("exactly one app region required".into());
        };
        if !pkg.header_crc_ok
            || pkg.format_version != 1
            || pkg.device_name != GP.name()
            || pkg.declared_file_size as usize != bytes.len()
            || !r.crc_ok
            || r.kind != 0x62
            || r.pad != 0
            || r.stream_off != 0
            || r.load_addr != BASE
            || r.payload_len != pkg.decompressed_size
            || r.payload_len as usize != r.data.len()
        {
            return Err("invalid HTFW model, region, length or CRC".into());
        }
        // gp180-pack uses this same compressor. Check the complete stream,
        // including the end marker, to reject trailing bytes after the app.
        if lzo1x_compress(&r.data) != bytes[76..] {
            return Err("expected a complete gp180-pack compressed stream".into());
        }
        let h = parse_app_header(&r.data).ok_or("missing app header")?;
        let n = h.s1_len as usize;
        if !h.is_stock_ff_prefix
            || r.data[8..16] != *b"V013\0\0\0\0"
            || !h.segments_in_bounds
            || h.s1_off != BASE + 40
            || h.s1_dst != 0
            || !(704..=e1::MAX_ITCM).contains(&n)
            || n % 4 != 0
            || h.s1_off.checked_add(h.s1_len) != Some(h.s2_off)
            || h.s2_dst as usize != e1::TEXT
            || h.s2_len as usize > e1::MAX_TEXT
            || r.data.len() != 40 + n + h.s2_len as usize + 2
            || r.data.len() + BASE as usize > e1::JOURNAL
            || !r.data.ends_with(&[0, 0])
            || h.initial_sp != Some(0x2000_8000)
            || h.active_irq_handlers < 5
        {
            return Err("invalid OpenGP180 app layout or vector table".into());
        }
        let first = &r.data[40..40 + n];
        let text = &r.data[40 + n..r.data.len() - 2];
        let itcm = e1::checked_code(first, text)?;
        for (i, word) in itcm[..704].chunks_exact(4).enumerate().skip(1) {
            let entry = u32le(word) as usize;
            if entry & 1 == 0 || !(704..itcm.len()).contains(&entry) {
                return Err(format!("invalid ITCM Thumb vector {i}"));
            }
        }
        // Match gp180-pack's unique device and boot ABI markers.
        for (prefix, expected) in [
            (b"OPENGP:GP-".as_slice(), GP.elf_marker().as_slice()),
            (b"OpenGP180-Stage".as_slice(), e1::STAGE),
        ] {
            let mut tags = itcm
                .windows(expected.len())
                .filter(|w| w.starts_with(prefix));
            if tags.next() != Some(expected) || tags.next().is_some() {
                return Err("missing or conflicting GP-180 application identity".into());
            }
        }
        Ok(Self { bytes, pkg })
    }
}

fn u32le(data: &[u8]) -> u32 {
    u32::from_le_bytes(data[..4].try_into().unwrap())
}

fn check_usb(tree: &Value) -> Result<()> {
    fn scan<'a>(items: &'a Value, found: &mut Vec<&'a Value>) {
        for item in items.as_array().into_iter().flatten() {
            if item["_name"] == GP.name() {
                found.push(item)
            }
            scan(&item["_items"], found);
        }
    }
    let mut found = Vec::new();
    scan(&tree["SPUSBHostDataType"], &mut found);
    scan(&tree["SPUSBDataType"], &mut found);
    let [row] = found.as_slice() else {
        return Err("expected exactly one GP-180 on USB".into());
    };
    let field = |key: &str, alt: &str| -> Option<u16> {
        let s = row
            .get(key)
            .or_else(|| row.get(alt))?
            .as_str()?
            .split_whitespace()
            .next()?;
        u16::from_str_radix(s.strip_prefix("0x")?, 16).ok()
    };
    if field("USBDeviceKeyVendorID", "vendor_id") != Some(0x84ef)
        || field("USBDeviceKeyProductID", "product_id") != Some(0x0189)
        || field("USBDeviceKeyProductVersion", "bcd_device") != Some(0x0100)
    {
        return Err("expected GP-180 Force Update 84EF:0189 bcdDevice 0100".into());
    }
    Ok(())
}

struct Usb {
    _input: MidiInputConnection<()>,
    output: MidiOutputConnection,
    rx: mpsc::Receiver<Vec<u8>>,
}

impl Usb {
    fn open() -> Result<Self> {
        if !cfg!(target_os = "macos") {
            return Err("GP-180 USB flashing requires macOS".into());
        }
        let state = Command::new("/usr/sbin/system_profiler")
            .args(["-json", "SPUSBHostDataType", "SPUSBDataType"])
            .output()
            .map_err(|e| e.to_string())?;
        if !state.status.success() {
            return Err("USB inventory failed".into());
        }
        check_usb(&serde_json::from_slice(&state.stdout).map_err(|e| e.to_string())?)?;
        let mut input = MidiInput::new("gp180-update").map_err(|e| e.to_string())?;
        input.ignore(Ignore::None);
        let output = MidiOutput::new("gp180-update").map_err(|e| e.to_string())?;
        let sources: Vec<_> = input
            .ports()
            .into_iter()
            .filter(|p| input.port_name(p).as_deref() == Ok(GP.name()))
            .collect();
        let dests: Vec<_> = output
            .ports()
            .into_iter()
            .filter(|p| output.port_name(p).as_deref() == Ok(GP.name()))
            .collect();
        let ([src], [dest]) = (sources.as_slice(), dests.as_slice()) else {
            return Err("expected exactly one named GP-180 MIDI pair".into());
        };
        let (tx, rx) = mpsc::sync_channel(256);
        let input = input
            .connect(
                src,
                "gp180-update-in",
                move |_, data, _| {
                    if data.first() == Some(&0xf0) && data.len() <= 1024 {
                        let _ = tx.try_send(data.to_vec());
                    }
                },
                (),
            )
            .map_err(|e| e.to_string())?;
        let output = output
            .connect(dest, "gp180-update-out")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            _input: input,
            output,
            rx,
        })
    }
}

// The same framed commands, parser, status checks and sequence run in the
// offline test. Only the local fake generates replies.
trait Wire {
    const SOURCE: &'static str;
    fn send(&mut self, bytes: &[u8]) -> Result<()>;
    fn receive(&mut self, wait: Duration) -> Result<Option<Vec<u8>>>;
    fn pause(&self, _delay: Duration) {}
}

impl Wire for Usb {
    const SOURCE: &'static str = "USB";
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.output.send(bytes).map_err(|e| e.to_string())
    }
    fn receive(&mut self, wait: Duration) -> Result<Option<Vec<u8>>> {
        match self.rx.recv_timeout(wait) {
            Ok(data) => Ok(Some(data)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MIDI disconnected".into()),
        }
    }
    fn pause(&self, delay: Duration) {
        thread::sleep(delay)
    }
}

fn check_packet(cmd: u32, p: &Packet) -> Result<()> {
    if cmd == SESSION {
        if p.cmd != SESSION || p.sub != 3 || p.body != BOOT {
            return Err("no confirmed GP-180 bootloader session".into());
        }
        return Ok(());
    }
    validate_mode2_step_reply("GP-180", cmd, Some(p), true)?;
    // Upstream accepts a short data body or no body on some replies.
    // Accept only a real 08/09 packet ACK or a matching status payload.
    if p.body.is_empty() && matches!(p.sub, 0x08 | 0x09) {
        return Ok(());
    }
    if p.body.len() < 5 || p.body[..2] != (cmd as u16).to_le_bytes() || p.body[4] != 0 {
        return Err(format!(
            "bad GP-180 status packet for {cmd:#x}, sub={:02x} len={}",
            p.sub,
            p.body.len()
        ));
    }
    Ok(())
}

enum Receipt {
    Packet(Packet),
    TransportAck,
    Missing,
}

// A queued response to the previous BLOCK must not be taken as approval
// for the next BLOCK. The loader may use an independent reply tag sequence.
fn check_idle(wire: &mut impl Wire, cmd: u32) -> Result<()> {
    let mut parser = Parser::default();
    for _ in 0..256 {
        let Some(data) = wire.receive(Duration::ZERO)? else {
            return Ok(());
        };
        match parser.receive(&data)? {
            Some(RxEvent::Ack { ok: true, .. })
            | Some(RxEvent::Control(ControlFrame::SynAck { .. })) => {}
            Some(RxEvent::Packet(p)) if cmd == HEAD && check_packet(SESSION, &p).is_ok() => {
                wire.send(&ack_sysex(parser.last_packet_tag))?;
            }
            _ => return Err("unexpected pending reply before next command".into()),
        }
    }
    Err("busy MIDI input before next command".into())
}

fn exchange<W: Wire>(
    wire: &mut W,
    tag: u8,
    sub: u8,
    cmd: u32,
    body: &[u8],
    timeout: Duration,
) -> Result<Receipt> {
    let source = W::SOURCE;
    let parts = frames(sub, cmd, body, tag, FRAME_SIZE_DEFAULT)?;
    if !matches!(cmd, SESSION | ABORT) {
        check_idle(wire, cmd)?;
    }
    for (i, f) in parts.iter().enumerate() {
        if i > 0 {
            wire.pause(Duration::from_micros(800))
        }
        wire.send(&to_sysex(f)?)?;
    }
    if parts.len() > 1 {
        wire.pause(Duration::from_millis(2))
    }
    let mut parser = Parser::default();
    let sent = Instant::now();
    let mut until = sent + timeout;
    let mut accepted = false;
    loop {
        let now = Instant::now();
        if now >= until {
            break;
        }
        let Some(data) = wire.receive(until - now)? else {
            break;
        };
        match parser.receive(&data)? {
            Some(RxEvent::Packet(p)) => {
                wire.send(&ack_sysex(parser.last_packet_tag))?;
                wire.pause(Duration::from_millis(1));
                eprintln!(
                    "[{source}] Mode2 reply cmd={:#04x} sub={:#04x} length={} tag={} after={}ms prefix={:02x?}",
                    p.cmd,
                    p.sub,
                    p.body.len(),
                    parser.last_packet_tag,
                    sent.elapsed().as_millis(),
                    &p.body[..p.body.len().min(8)]
                );
                // GP-180 can deliver both identical session replies after the
                // second SYN. ACK the late one, never count it as a HEAD reply.
                if cmd == HEAD && check_packet(SESSION, &p).is_ok() {
                    continue;
                }
                check_packet(cmd, &p)?;
                return Ok(Receipt::Packet(p));
            }
            Some(RxEvent::Ack { tag: id, ok }) if id == tag => {
                if !ok {
                    return Err(format!("negative transport ACK for {cmd:#x}"));
                }
                if matches!(cmd, HEAD | ABORT | FINISH) {
                    // Like both upstream USB implementations, allow a matching
                    // transport ACK only here. Give late semantic errors priority.
                    accepted = true;
                    until = until.min(Instant::now() + Duration::from_millis(200));
                }
            }
            Some(RxEvent::Control(ControlFrame::Syn { .. })) if cmd == SESSION => {
                wire.send(&build_syn_ack_sysex(2))?;
            }
            Some(RxEvent::Control(
                ControlFrame::ResendReq { .. } | ControlFrame::Window { .. },
            )) => return Err("unexpected request for retransmission, stopped".into()),
            Some(RxEvent::Control(ControlFrame::Syn { .. })) => return Err("session reset".into()),
            _ => {}
        }
    }
    if accepted {
        eprintln!("[{source}] Mode2 transport ACK cmd={cmd:#04x} tag={tag}");
        Ok(Receipt::TransportAck)
    } else {
        Ok(Receipt::Missing)
    }
}

fn program<W: Wire>(wire: &mut W, image: &Image) -> Result<()> {
    let source = W::SOURCE;
    let mut tag = 1;
    wire.send(&build_syn_sysex(2))?;
    wire.pause(Duration::from_millis(70));
    if !matches!(
        exchange(wire, tag, 3, SESSION, &[], Duration::from_secs(3))?,
        Receipt::Packet(_)
    ) {
        // Retry only the session handshake, before any programming commands.
        tag += 1;
        wire.send(&build_syn_sysex(2))?;
        wire.pause(Duration::from_millis(100));
        if !matches!(
            exchange(wire, tag, 3, SESSION, &[], Duration::from_secs(3))?,
            Receipt::Packet(_)
        ) {
            return Err("GP-180 session timeout".into());
        }
    }
    let mut failed = false;
    let mut next = 1u16;
    let mut verified = false;
    let result = run_mode2_flash_sequence_checked(
        &image.bytes,
        &image.pkg,
        |sub, cmd, body, required, timeout| {
            // No reissuing programming commands on timeout, even if the
            // shared GP-150 sequencer would usually retry. CLOSE on error only.
            if failed && cmd != ABORT {
                return Err("transfer already stopped".into());
            }
            match (sub, cmd, required) {
                (0, HEAD, false) | (1, SPEC, true) | (1, VERIFY, true) | (0, ABORT, false) => {}
                (1, BLOCK, true) if body.get(4..6) == Some(&next.to_le_bytes()) => {
                    next += 1;
                }
                (0, FINISH, false) if verified => {}
                _ => return Err("unexpected or repeated command in transfer sequence".into()),
            }
            // Same nonzero seven-bit message tags as the upstream USB link.
            // E1 crosses the wrap several times. The block index is u16.
            tag = tag % 127 + 1;
            eprintln!(
                "[{source}] Mode2 request cmd={cmd:#04x} tag={tag} bytes={}",
                body.len()
            );
            match exchange(wire, tag, sub, cmd, body, timeout) {
                Ok(Receipt::Packet(reply)) => {
                    if cmd == VERIFY {
                        verified = true;
                    }
                    Ok(Some(reply))
                }
                Ok(Receipt::TransportAck) if !required => Ok(None),
                result => {
                    failed = true;
                    let reason = result
                        .err()
                        .unwrap_or_else(|| "no matching positive response".into());
                    eprintln!("[{source}] Mode2 cmd={cmd:#x} failed: {reason}");
                    // The shared GP-150 sequencer recognizes "NACK" and
                    // "timed out" strings as retryable. Neither is safe here.
                    Err(format!(
                        "Mode2 stopped at {cmd:#x}, writes were not retried"
                    ))
                }
            }
        },
        true,
        None,
        &mut |_, msg| eprintln!("[{source}] {msg}"),
    )?;
    wire.pause(Duration::from_millis(200));
    let r = &image.pkg.regions[0];
    if !verified
        || !result.ok
        || result.regions_done != 1
        || result.received_len != r.payload_len
        || result.crc16 != r.crc16_expected
    {
        return Err("unconfirmed update status".into());
    }
    Ok(())
}

#[derive(Default)]
struct Fake {
    parser: Parser,
    rx: std::collections::VecDeque<Vec<u8>>,
    received: Vec<u8>,
    log: Vec<u32>,
}

impl Wire for Fake {
    const SOURCE: &'static str = "SIMULATED";
    fn send(&mut self, data: &[u8]) -> Result<()> {
        let Some(RxEvent::Packet(p)) = self.parser.receive(data)? else {
            return Ok(());
        };
        self.log.push(p.cmd);
        if p.cmd == SPEC
            && (p.body.len() != 28
                || p.body[..6] != [0x20, 0, 2, 0, 0x62, 0]
                || p.body[8..12] != [0; 4]
                || u32le(&p.body[12..]) != BASE
                || u32le(&p.body[20..]) as usize != MODE2_FW_BLOCK_SIZE)
        {
            return Err("wrong Mode 2 target".into());
        }
        if p.cmd == BLOCK {
            if p.body.len() < 8
                || usize::from(u16::from_le_bytes([p.body[6], p.body[7]])) != p.body.len() - 8
            {
                return Err("wrong Mode 2 block size".into());
            }
            self.received.extend_from_slice(&p.body[8..]);
        }
        self.rx.push_back(ack_sysex(self.parser.last_packet_tag));
        let (sub, body) = if p.cmd == SESSION {
            (3, BOOT.to_vec())
        } else {
            (0x08 | p.sub, vec![])
        };
        for f in frames(
            sub,
            p.cmd,
            &body,
            self.parser.last_packet_tag,
            FRAME_SIZE_DEFAULT,
        )? {
            self.rx.push_back(to_sysex(&f)?);
        }
        Ok(())
    }
    fn receive(&mut self, _wait: Duration) -> Result<Option<Vec<u8>>> {
        Ok(self.rx.pop_front())
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [op, path, flag, hash] = args.as_slice() else {
        return Err("usage: gp180-update --dry-run|--flash OpenGP180.bin --sha256 HEX".into());
    };
    if !matches!(op.as_str(), "--dry-run" | "--flash") || flag != "--sha256" {
        return Err("explicit mode and digest required".into());
    }
    let mut bytes = vec![];
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(e1::MAX_BIN as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let image = Image::checked(bytes, hash)?;
    let r = &image.pkg.regions[0];
    eprintln!(
        "GP-180 (E1 boot ABI) sha256={hash} kind=0x62 base={BASE:#x} bytes={} crc16={:04x}",
        r.payload_len, r.crc16_expected
    );
    let mut fake = Fake::default();
    eprintln!("Starting offline stream validation with simulated replies");
    program(&mut fake, &image)?;
    if fake.received != r.data || fake.log.last() != Some(&FINISH) {
        return Err("offline reassembly or FINISH failed".into());
    }
    println!(
        "PASS offline GP-180 wire round trip, {} blocks",
        r.data.len().div_ceil(MODE2_FW_BLOCK_SIZE)
    );
    if op == "--flash" {
        let mut device = Usb::open()?;
        eprintln!("USB 84EF:0189 bcdDevice 0100, checking live session");
        program(&mut device, &image)?;
        println!(
            "GP-180 Mode 2 VERIFY and FINISH acknowledged. Check physical startup separately."
        );
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("GP-180 update stopped: {error}");
        std::process::exit(1)
    }
}

#[cfg(test)]
#[path = "gp180-update/tests.rs"]
mod tests;
