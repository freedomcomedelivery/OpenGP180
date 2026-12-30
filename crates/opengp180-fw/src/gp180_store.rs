// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 E1. Within the stock 0x62 application span [0x38000,0x54cf4c)
//! the sub-3.25 MiB two-segment application never reaches 0x400000.
//! R1 at 0x400000 is read-only. R2 has its own directory and detail sectors.
//! The stock flash config at 0x10b60 uses 0x4000 KiB, 4 KiB erase and 256 B
//! pages. The 0x33ddc LUT confirms 0x0b, 0x06, 0x05, 0x35, 0x20 and 0x02.
//! No flash configuration writes, XIP reads or GP-150 save addresses.

use crate::gp180_board::{delay_us, get, put};
use opengp150_core::{Device, bt_proto::crc32_ieee, performance::rig};

pub const MAX: usize = 1024;
const _: () = assert!(opengp150_core::performance::rig::ROOT_SIZE <= MAX);
const APP: u32 = 0x38000;
const CODE: u32 = APP + 40;
const ITCM: u32 = 224 * 1024;
const R1: [u32; 2] = [0x400000, 0x401000];
const SLOTS: [u32; 2] = [0x414000, 0x415000];
const SECTOR: usize = 4096;
const PAGE: usize = 256;
const HEADER: usize = 24;
const MAGIC: [u8; 8] = *b"OG180-SV";
const SCHEMA: u16 = 1;
const SNAP_BEGIN: u32 = 0x740000;
const SNAP_END: u32 = 0x7c0000; // end of physical slot 124, exclusive
const _: () = assert!(
    CODE + ITCM + 0x300000 + 2 <= R1[0]
        && R1[0] + 20 * 4096 == SLOTS[0]
        && SLOTS[0].is_multiple_of(4096)
        && SLOTS[1] == SLOTS[0] + 4096
        && SLOTS[1] + 4096 <= 0x54cf4c
        && PAGE + MAX <= SECTOR
);

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Code {
    Empty = 1,
    Loaded = 2,
    Saved = 3,
    Unavailable = 4,
    Timeout = 5,
    Controller = 6,
    Jedec = 7,
    Geometry = 8,
    WrongImage = 9,
    Protected = 10,
    Verify = 11,
    Invalid = 12,
    Damaged = 13,
    UnsupportedSchema = 14,
}
type Result<T> = core::result::Result<T, Code>;

// Written and consumed only by the foreground owner. Never used by an ISR.
static mut DIAG: [u32; 4] = [0; 4];
static mut MOUNTED: bool = false;
static mut DETAIL: [u32; 4] = [0; 4];
static mut CAPTURED: bool = false;
static mut TRACE: u32 = 0;
static mut EXTRA: [u32; 11] = [0; 11];
static mut POINT: u32 = 0;
static mut ACCESS: bool = false;

/// Original 6 muxes (5 bits each), original SCLK/DATA daisies (nibbles,
/// bad pad bitmap at bit 24), CSCMR1, CCSR, PLL3, CCGR4, CCGR6. Then current
/// CSCMR1, INTR, STS1 and checkpoint << 24 | detail. A checkpoint names the
/// attempted operation and its low 24 bits are a register, address or reply.
/// # Safety
/// As for status(). Does not read MMIO from the diagnostic request.
pub unsafe fn extra() -> [u32; 11] {
    unsafe { EXTRA }
}

fn point(step: u32, detail: u32) {
    unsafe {
        POINT = step << 24 | (detail & 0x00ff_ffff);
    }
}

/// First observed [CCGR6, MCR0, FLSHA1CR0, latest load/save or failed read].
/// Unread registers are 0xffffffff. Word 3 = stage << 24 | opcode << 16 | Code.
/// Stages: 1 clocks/pads, 2 controller, 3 ID, 4 program identity, 5 journal,
/// 6 SFDP, 7 erase/program, 8 readback, 9 SnapTone. Read success is silent.
/// # Safety
/// As for status().
pub unsafe fn diagnostics() -> [u32; 4] {
    unsafe { DETAIL }
}

fn stage(step: u32) {
    unsafe {
        TRACE = step << 24;
    }
}

fn finish(code: Code) {
    unsafe {
        DIAG[1] = code as u32;
        DETAIL[3] = TRACE | code as u32;
        EXTRA[7] = get(CSCMR1);
        EXTRA[8] = if ACCESS { rd(INTR) } else { u32::MAX };
        EXTRA[9] = if ACCESS { rd(0xe4) } else { u32::MAX };
        EXTRA[10] = POINT;
    }
}

/// [JEDEC in wire order (e.g. 0xef4018), Code, generation, sector offset].
/// Zero means not yet probed. A timed-out command retains the last JEDEC ID.
/// # Safety
/// Only call from the foreground owner of this module.
pub unsafe fn status() -> [u32; 4] {
    unsafe { DIAG }
}

const FLEX: usize = 0x402a8000;
const INTR: usize = 0x14;
const ERR: u32 = 0x80a;
const DONE: u32 = 1;
const TX_EMPTY: u32 = 1 << 6;
const LUT: usize = 0x200 + 15 * 16;

#[inline(always)]
fn rd(off: usize) -> u32 {
    unsafe { get(FLEX + off) }
}
#[inline(always)]
fn wr(off: usize, value: u32) {
    unsafe { put(FLEX + off, value) }
}

fn wait(off: usize, mask: u32, want: u32) -> Result<()> {
    for _ in 0..50_000 {
        let value = rd(off);
        if off == INTR && value & ERR != 0 {
            return Err(Code::Controller);
        }
        if value & mask == want {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(Code::Timeout)
}

const CCGR6: usize = 0x400f_c080;
const CSCMR1: usize = 0x400f_c01c;
const MUX: usize = 0x401f_8000;
const GATE: u32 = 3 << 10;
const FIELDS: u32 = (3 << 29) | (7 << 23);
const ROOT: u32 = (1 << 29) | (3 << 23);
const DAISY: [usize; 5] = [0x4c8, 0x4a8, 0x4ac, 0x4b0, 0x4b4];
const PAD: u32 = 0x1b0b0;
const ALT1: u32 = 1 | 1 << 5 | 1 << 10 | 1 << 15 | 1 << 20 | 1 << 25;

fn pads() -> (u32, u32) {
    let (mut modes, mut input) = (0, 0);
    for n in 0..6 {
        let addr = MUX + 0x1ec + 4 * n;
        modes |= (unsafe { get(addr) } & 31) << (5 * n);
        if unsafe { get(addr + 0x1f0) } & 0x1f8f9 != PAD {
            input |= 1 << (24 + n);
        }
    }
    for (n, off) in DAISY.into_iter().enumerate() {
        input |= (unsafe { get(MUX + off) } & 15) << (4 * n);
    }
    (modes, input)
}

fn settled() -> Result<()> {
    for _ in 0..50_000 {
        if unsafe { get(0x400f_c048) } & 0x1002b == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    point(4, unsafe { get(0x400f_c048) });
    Err(Code::Timeout)
}

// GP-180 1.1.1 at 0x4b84..0x4ba0 gates only FlexSPI1, selects PLL3_SW
// and divides it by four. USB1 has already locked PLL3 at 480 MHz. Leave
// the PLL itself, CCSR, SAI1 and all unrelated gates unchanged. The stock
// setup at 0x5324..0x5a42 selects SS0, SCLK and DATA0..3 on GPIO_SD_B1.
// The preceding DQS pad (+0x1e8) is codec SDA; never remux that pad.
fn setup(initial: bool) -> Result<()> {
    unsafe {
        let gate = get(CCGR6);
        let iomux = get(0x400f_c078);
        let root = get(CSCMR1);
        let ccsr = get(0x400f_c00c);
        let pll = get(0x400d_8010);
        let mux = if iomux & 4 != 0 {
            pads()
        } else {
            (u32::MAX, u32::MAX)
        };
        if initial {
            CAPTURED = true;
            DETAIL = [gate, u32::MAX, u32::MAX, 0];
            EXTRA = [mux.0, mux.1, root, ccsr, pll, iomux, gate, 0, 0, 0, 0];
        }
        if iomux & 4 == 0 {
            point(1, iomux);
            return Err(Code::Unavailable);
        }
        if pll & 0x8001_3002 != 0x8000_3000 {
            point(2, pll);
            return Err(Code::Unavailable);
        }
        if ccsr & 1 != 0 {
            point(3, ccsr);
            return Err(Code::Unavailable);
        }
        if root & FIELDS == ROOT && mux == (ALT1, 0) && gate & GATE == GATE {
            return Ok(());
        }
        settled()?;
        put(CCGR6, gate & !GATE);
        if get(CCGR6) & GATE != 0 {
            point(5, get(CCGR6));
            return Err(Code::Unavailable);
        }
        put(CSCMR1, (root & !FIELDS) | ROOT);
        settled()?;
        if get(CSCMR1) & FIELDS != ROOT {
            point(6, get(CSCMR1) >> 8);
            return Err(Code::Unavailable);
        }
        for n in 0..6 {
            let addr = MUX + 0x1ec + 4 * n;
            put(addr + 0x1f0, PAD);
            put(addr, 1);
        }
        for off in DAISY {
            put(MUX + off, 0);
        }
        let check = pads();
        if check != (ALT1, 0) {
            point(
                7,
                if check.0 != ALT1 {
                    check.0 ^ ALT1
                } else {
                    check.1 | check.1 >> 8
                },
            );
            return Err(Code::Unavailable);
        }
        put(CCGR6, gate | GATE);
        if get(CCGR6) & GATE != GATE {
            point(8, get(CCGR6));
            return Err(Code::Unavailable);
        }
    }
    Ok(())
}

fn controller() -> Result<()> {
    stage(1);
    let initial = unsafe {
        ACCESS = false;
        !CAPTURED
    };
    setup(initial)?;
    stage(2);
    unsafe {
        ACCESS = true;
    }
    let mcr = rd(0);
    let size = rd(0x60);
    if initial {
        unsafe {
            DETAIL[1] = mcr;
            DETAIL[2] = size;
        }
    }
    if mcr & 1 != 0 {
        point(9, mcr);
        return Err(Code::Unavailable);
    }
    let config = rd(0x80);
    for cfg in [config, config >> 8] {
        if (cfg & 15) + ((cfg >> 5) & 7) >= 15 {
            point(10, config);
            return Err(Code::Unavailable);
        }
    }
    point(11, rd(0xe0));
    if mcr & 2 == 0 {
        wait(0xe0, 3, 3)?;
    }
    // GP-180 v1.1.1 routine 0x10b60..0x10bd2 through A1 init. Rebuild the
    // IP path even if the loader left MDIS set or A1 unconfigured. Use the
    // same internal loopback and divide the 120 MHz root by 8 to 15 MHz.
    // No AHB reads, no dependency on or writes to the loader's LUT 0..14.
    const SLOW: u32 = 0xffff_1700;
    if mcr != SLOW || size != 0x4000 || rd(0x70) != 0x20063 || rd(0xc0) != 0x100 {
        wr(0, mcr | 2);
        wr(0, SLOW | 2);
        wr(4, 0xffff_ffff);
        wr(8, 0x2000_0000);
        wr(0x10, 0);
        wr(0x60, 0x4000);
        wr(0x70, 0x20063);
        wr(0xc0, 0x100);
        wr(0, SLOW);
        wr(0, SLOW | 1);
        point(12, rd(0));
        wait(0, 3, 0)?;
        wait(0xe0, 3, 3)?;
        if rd(0) != SLOW || rd(0x60) != 0x4000 || rd(0x70) != 0x20063 {
            return Err(Code::Controller);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Op {
    Id,
    Sfdp,
    Read,
    Status1,
    Status2,
    Enable,
    Erase,
    Program,
}
impl Op {
    fn sequence(self) -> [u32; 2] {
        match self {
            Self::Id => [0x2404_049f, 0],
            Self::Sfdp => [0x0818_045a, 0x2404_3008],
            Self::Read => [0x0818_040b, 0x2404_3008],
            Self::Status1 => [0x2404_0405, 0],
            Self::Status2 => [0x2404_0435, 0],
            Self::Enable => [0x0406, 0],
            Self::Erase => [0x0818_0420, 0],
            Self::Program => [0x0818_0402, 0x2004],
        }
    }
}

// Only scratch sequence 15 is modified. ISEQNUM=0 always runs one sequence.
// Validate the actual IP command and address just before triggering, even
// when an upper-layer record or transfer length is malformed.
fn command(op: Op, addr: u32, rx: &mut [u8], tx: &[u8]) -> Result<()> {
    let [a, b] = op.sequence();
    unsafe {
        TRACE = (TRACE & 0xff00_0000) | ((a & 255) << 16);
    }
    let len = rx.len() + tx.len();
    let valid = match op {
        Op::Erase => (SLOTS.contains(&addr) || data_sector(addr)) && len == 0,
        Op::Program => {
            rx.is_empty()
                && !tx.is_empty()
                && tx.len() <= PAGE
                && (SLOTS.iter().any(|&base| {
                    (addr == base && len == HEADER)
                        || matches!(addr.checked_sub(base), Some(256 | 512 | 768))
                }) || (data_sector(addr & !4095)
                    && addr % 256 == 0
                    && addr % 4096 < DETAIL_SIZE as u32
                    && len == PAGE))
        }
        Op::Enable => addr == 0 && len == 0,
        _ => {
            tx.is_empty()
                && (1..=64).contains(&rx.len())
                && addr
                    .checked_add(len as u32)
                    .is_some_and(|end| end <= 0x0100_0000)
        }
    };
    if !valid {
        return Err(Code::Invalid);
    }
    point(13, addr);
    wait(0xe0, 3, 3)?;
    let words = [a, b, 0, 0];
    let loaded = || {
        words
            .iter()
            .enumerate()
            .all(|(i, &word)| rd(LUT + i * 4) == word)
    };
    if !loaded() {
        wr(0x18, 0x5af0_5af0);
        wr(0x1c, 2);
        for (i, &word) in words.iter().enumerate() {
            wr(LUT + i * 4, word);
        }
        wr(0x18, 0x5af0_5af0);
        wr(0x1c, 1);
        if !loaded() {
            point(14, rd(LUT));
            return Err(Code::Controller);
        }
    }
    wr(INTR, ERR | DONE | TX_EMPTY | (1 << 5));
    wr(0xb8, 1);
    wr(0xbc, 1);
    wr(0xa0, addr);
    let ip = (15 << 16) | len as u32;
    wr(0xa4, ip);
    if rd(0xa0) != addr || rd(0xa4) != ip {
        point(15, rd(0xa0));
        return Err(Code::Controller);
    }
    point(16, addr);
    wr(0xb0, 1);
    for eight in tx.chunks(8) {
        wait(INTR, TX_EMPTY, TX_EMPTY)?;
        for (i, bytes) in eight.chunks(4).enumerate() {
            let mut word = [0xff; 4];
            word[..bytes.len()].copy_from_slice(bytes);
            wr(0x180 + 4 * i, u32::from_le_bytes(word));
        }
        wr(INTR, TX_EMPTY);
    }
    wait(INTR, DONE, DONE)?;
    if !rx.is_empty() {
        // At most 64 B fits in one 128 B RX FIFO. Read only complete commands.
        if ((rd(0xf0) & 255) as usize) * 8 < rx.len() {
            point(17, rd(0xf0));
            return Err(Code::Controller);
        }
        for (i, bytes) in rx.chunks_mut(4).enumerate() {
            bytes.copy_from_slice(&rd(0x100 + i * 4).to_le_bytes()[..bytes.len()]);
        }
    }
    point(18, addr);
    if matches!(op, Op::Id | Op::Status1 | Op::Status2) {
        point(19, rd(0x100));
    }
    Ok(())
}

fn fetch(mut addr: u32, bytes: &mut [u8]) -> Result<()> {
    for dst in bytes.chunks_mut(64) {
        command(Op::Read, addr, dst, &[])?;
        addr += dst.len() as u32;
    }
    Ok(())
}
// A spurious empty or damaged header must never redirect an erase toward
// the most recent valid record. Read all candidate metadata and payloads
// twice before choosing a destination, including non-journal stock bytes.
fn stable(addr: u32, bytes: &mut [u8]) -> Result<()> {
    fetch(addr, bytes)?;
    let mut copy = [0; 64];
    for (i, chunk) in bytes.chunks(64).enumerate() {
        fetch(addr + i as u32 * 64, &mut copy[..chunk.len()])?;
        if chunk != &copy[..chunk.len()] {
            return Err(Code::Verify);
        }
    }
    Ok(())
}

fn sr(op: Op) -> Result<u8> {
    let mut v = [0];
    command(op, 0, &mut v, &[])?;
    Ok(v[0])
}
fn ready(limit: usize) -> Result<u8> {
    for _ in 0..limit {
        let value = sr(Op::Status1)?;
        if value & 1 == 0 {
            return Ok(value);
        }
        delay_us(100);
    }
    Err(Code::Timeout)
}

fn le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

// JEDEC SFDP basic parameter table. Read only, no entry into 4-byte mode.
// Older parts may lack SFDP. In that case admit only identified 128 Mbit
// Winbond/GigaDevice variants with known 256 B pages and 0x20 erase.
fn geometry(id: u32) -> Result<()> {
    let known = matches!(id, 0xef4018 | 0xef6018 | 0xef7018 | 0xc84018 | 0xc86018);
    let mut header = [0; 16];
    command(Op::Sfdp, 0, &mut header, &[])?;
    if &header[..4] != b"SFDP" {
        return if known && (header == [0xff; 16] || header == [0; 16]) {
            Ok(())
        } else {
            Err(Code::Geometry)
        };
    }
    if header[5] != 1 || header[8] != 0 || header[10] != 1 || header[11] < 9 || header[15] != 255 {
        return Err(Code::Geometry);
    }
    let at = le(&header, 12) & 0xffffff;
    let mut params = [0; 44];
    let n = if header[11] >= 11 { 44 } else { 36 };
    command(Op::Sfdp, at, &mut params[..n], &[])?;
    let address_mode = (le(&params, 0) >> 17) & 3;
    let erase = params[28..36]
        .chunks_exact(2)
        .any(|pair| pair == [12, 0x20]);
    let pages = if n >= 44 {
        (params[40] >> 4) == 8
    } else {
        known
    };
    if !matches!(le(&params, 4), 0x07ff_ffff | 0x8000_001b) || address_mode > 1 || !erase || !pages
    {
        return Err(Code::Geometry);
    }
    Ok(())
}

fn identity() -> Result<()> {
    let mut app = [0; 48];
    stable(APP, &mut app)?;
    let n = le(&app, 20);
    if &app[8..12] != b"V013"
        || le(&app, 16) != CODE
        || !(768..=ITCM).contains(&n)
        || n % 4 != 0
        || le(&app, 24) != 0
        || le(&app, 28) != CODE + n
        || !(4..=0x300000).contains(&le(&app, 32))
        || le(&app, 32) % 4 != 0
        || le(&app, 36) != 0x8000_0000
        || le(&app, 40) != 0x2000_8000
        || le(&app, 44) != unsafe { get(4) }
        || le(&app, 44) & 1 == 0
    {
        return Err(Code::WrongImage);
    }
    // GP-180 identity is model text plus USB and preset IDs. Compare the
    // installed vector table, tag and markers against this running firmware.
    // This identifies the application, not the silkscreen of the physical PCB.
    #[cfg(target_os = "none")]
    let marker = core::ptr::addr_of!(crate::DEVICE_MARKER) as usize;
    #[cfg(not(target_os = "none"))]
    let marker = 0x30c;
    if !(704..=n as usize - 48).contains(&marker) || marker % 4 != 0 {
        return Err(Code::WrongImage);
    }
    let mut bytes = [0; 64];
    // First 704 bytes are vectors. Next 64 bytes include the reset routine.
    for start in (0..768).step_by(64) {
        fetch(CODE + start as u32, &mut bytes)?;
        for i in (0..64).step_by(4) {
            if start + i != 0 && le(&bytes, i) != unsafe { get(start + i) } {
                return Err(Code::WrongImage);
            }
        }
    }
    stable(CODE + marker as u32, &mut bytes[..48])?;
    let device = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(crate::DEVICE_MARKER)) };
    if bytes[..24] != device || &bytes[39..41] != b"E1" {
        return Err(Code::WrongImage);
    }
    for i in (24..48).step_by(4) {
        if le(&bytes, i) != unsafe { get(marker + i) } {
            return Err(Code::WrongImage);
        }
    }
    Ok(())
}

fn probe() -> Result<u32> {
    stage(1);
    unsafe {
        MOUNTED = false;
    }
    if crate::BOARD != Device::Gp180 || unsafe { get(0xe000_ed00) } & 0xff0f_fff0 != 0x410f_c270 {
        return Err(Code::WrongImage);
    }
    controller()?;
    stage(3);
    let mut last = 0;
    for attempt in 0..2 {
        let mut raw = [0; 3];
        command(Op::Id, 0, &mut raw, &[])?;
        let id = u32::from_be_bytes([0, raw[0], raw[1], raw[2]]);
        unsafe {
            DIAG[0] = id;
        }
        if matches!(raw[0], 0 | 0xff | 0x7f)
            || matches!(raw[1], 0 | 0xff)
            || raw[2] != 0x18
            || (attempt == 1 && last != id)
        {
            return Err(Code::Jedec);
        }
        last = id;
    }
    ready(100)?;
    stage(4);
    identity()?;
    unsafe {
        MOUNTED = true;
    }
    Ok(last)
}

// Program only complete page-aligned payload pieces, then the small commit
// header last. Refuse a protected chip. Never modify protection registers.
fn mutate(op: Op, addr: u32, data: &[u8]) -> Result<()> {
    stage(7);
    if ready(100)? & 0x7e != 0 || sr(Op::Status2)? & 0x40 != 0 {
        return Err(Code::Protected);
    }
    command(Op::Enable, 0, &mut [], &[])?;
    if sr(Op::Status1)? & 0x7f != 2 {
        return Err(Code::Protected);
    }
    command(op, addr, &mut [], data)?;
    let count = if matches!(op, Op::Erase) { 8000 } else { 200 };
    if ready(count)? & 2 != 0 {
        return Err(Code::Verify);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Entry {
    slot: u32,
    generation: u32,
    len: usize,
    crc: u32,
}

impl Entry {
    fn header(self) -> [u8; HEADER] {
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(&MAGIC);
        h[8..10].copy_from_slice(&SCHEMA.to_le_bytes());
        h[10..12].copy_from_slice(&(self.len as u16).to_le_bytes());
        h[12..16].copy_from_slice(&self.generation.to_le_bytes());
        h[16..20].copy_from_slice(&self.crc.to_le_bytes());
        let checksum = crc32_ieee(&h[..20]);
        h[20..].copy_from_slice(&checksum.to_le_bytes());
        h
    }
    fn publish(self) {
        unsafe {
            DIAG[2] = self.generation;
            DIAG[3] = self.slot;
        }
    }
}

fn scan(dst: &mut [u8; MAX], roots: [u32; 2]) -> Result<Option<Entry>> {
    stage(5);
    let mut found: Option<Entry> = None;
    let mut damaged = false;
    for slot in roots {
        let mut h = [0; HEADER];
        stable(slot, &mut h)?;
        if h[..8] != MAGIC {
            continue;
        }
        if crc32_ieee(&h[..20]) != le(&h, 20) {
            damaged = true;
            continue;
        }
        if h[8..10] != SCHEMA.to_le_bytes() {
            return Err(Code::UnsupportedSchema);
        }
        let len = u16::from_le_bytes([h[10], h[11]]) as usize;
        if !(1..=MAX).contains(&len) {
            damaged = true;
            continue;
        }
        let e = Entry {
            slot,
            len,
            generation: le(&h, 12),
            crc: le(&h, 16),
        };
        let mut scratch = [0; MAX];
        stable(slot + PAGE as u32, &mut scratch[..len])?;
        if crc32_ieee(&scratch[..len]) != e.crc {
            damaged = true;
            continue;
        }
        if found.is_none_or(|prev| (e.generation.wrapping_sub(prev.generation) as i32) > 0) {
            found = Some(e);
            dst.copy_from_slice(&scratch);
        }
    }
    if let Some(e) = found {
        if roots == SLOTS {
            e.publish();
        }
    } else if damaged {
        return Err(Code::Damaged);
    }
    Ok(found)
}

fn store(src: &[u8], expected: Option<u32>) -> Result<()> {
    stage(5);
    if !(1..=MAX).contains(&src.len()) {
        return Err(Code::Invalid);
    }
    let id = probe()?;
    // Geometry is mandatory for mutation only. A malformed SFDP table must
    // not block the read-only factory SnapTone path after identity succeeds.
    stage(6);
    geometry(id)?;
    let mut scratch = [0; MAX];
    let prev = match scan(&mut scratch, SLOTS) {
        Err(Code::Damaged) if expected.is_none() => None,
        other => other?,
    };
    // A remote read-modify-write must still refer to the same complete
    // journal entry immediately before the first erase command.
    if expected.is_some_and(|g| g != prev.map_or(0, |p| p.generation)) {
        return Err(Code::Invalid);
    }
    let slot = if prev.is_some_and(|e| e.slot == SLOTS[0]) {
        SLOTS[1]
    } else {
        SLOTS[0]
    };
    let entry = Entry {
        slot,
        generation: prev.map_or(1, |e| e.generation.wrapping_add(1)),
        len: src.len(),
        crc: crc32_ieee(src),
    };
    mutate(Op::Erase, slot, &[])?;
    stage(8);
    for offset in (0..SECTOR).step_by(MAX) {
        fetch(slot + offset as u32, &mut scratch)?;
        if scratch != [0xff; MAX] {
            return Err(Code::Verify);
        }
    }
    let payload = slot + PAGE as u32;
    for (i, page) in src.chunks(PAGE).enumerate() {
        mutate(Op::Program, payload + (i * PAGE) as u32, page)?;
    }
    stage(8);
    fetch(payload, &mut scratch[..src.len()])?;
    if scratch[..src.len()] != *src {
        return Err(Code::Verify);
    }
    let h = entry.header();
    mutate(Op::Program, slot, &h)?;
    stage(8);
    let mut verify = [0; HEADER];
    fetch(slot, &mut verify)?;
    fetch(payload, &mut scratch[..src.len()])?;
    if verify != h || scratch[..src.len()] != *src {
        return Err(Code::Verify);
    }
    entry.publish();
    Ok(())
}

/// Probe and recover the newest complete D1 save. None leaves the caller's
/// factory defaults active. The data format inside the payload is caller-owned.
/// # Safety
/// The caller owns FlexSPI1 exclusively. Run after pins() and USB PLL setup.
pub unsafe fn load(dst: &mut [u8; MAX]) -> Option<usize> {
    let result = probe().and_then(|_| scan(dst, SLOTS));
    let (code, len) = match result {
        Ok(Some(e)) => (Code::Loaded, Some(e.len)),
        Ok(None) => (Code::Empty, None),
        Err(e) => (e, None),
    };
    finish(code);
    len
}

/// Call only for an explicit SAVE action, never from the audio or USB ISR.
/// # Safety
/// As for load(). The audio interrupt may continue running from ITCM.
pub unsafe fn save(src: &[u8]) -> bool {
    let r = store(src, None);
    finish(r.err().unwrap_or(Code::Saved));
    r.is_ok()
}

/// Guarded commit for the BLE bank dispatcher. No recovery writes on
/// unreadable storage. The caller must have validated the ODP payload.
/// # Safety
/// Same exclusive foreground FlexSPI ownership as save().
pub unsafe fn save_bank(src: &[u8], expected: u32) -> bool {
    let r = store(src, Some(expected));
    finish(r.err().unwrap_or(Code::Saved));
    r.is_ok()
}

/// Read only the SnapTone catalog and physical slot range. Offset is absolute
/// in NOR. No application, bootloader or unrelated bank read is exposed.
/// # Safety
/// As for load(). Call load() first, including on a device with no save yet.
pub unsafe fn read(offset: u32, dst: &mut [u8]) -> bool {
    if !unsafe { MOUNTED }
        || offset < SNAP_BEGIN
        || offset >= SNAP_END
        || dst.is_empty()
        || dst.len() > (SNAP_END - offset) as usize
    {
        return false;
    }
    let result = controller().and_then(|_| {
        stage(9);
        ready(100)?;
        fetch(offset, dst)
    });
    if let Err(e) = result {
        finish(e);
        unsafe {
            MOUNTED = false;
        }
    }
    result.is_ok()
}

/// # Safety
/// Only from ITCM startup, before enabling DMA or data cache.
#[cfg(target_os = "none")]
#[unsafe(link_section = ".text.itcm_boot")]
pub unsafe fn read_image(source: u32, bytes: usize) -> bool {
    if source < CODE + 768
        || source > CODE + ITCM
        || bytes > 0x300000
        || controller().is_err()
        || ready(100).is_err()
    {
        return false;
    }
    let dst = unsafe { core::slice::from_raw_parts_mut(0x80000000 as *mut u8, bytes) };
    fetch(source, dst).is_ok()
}

// E1 full presets. Two pagesets for each location. Only the journal root
// record can publish a pageset. Program and read back the inactive set first.
const DATA_BASE: u32 = 0x416000;
const COPIES: u8 = rig::SECTORS as u8;
const DATA_END: u32 = DATA_BASE + COPIES as u32 * 4096;
const _: () = assert!(DATA_END == 0x4ec000);
pub const DETAIL_SIZE: usize = rig::DETAIL_SIZE;
const _: () = assert!(DATA_BASE == SLOTS[1] + 4096 && DATA_END < 0x54cf4c);
fn data_sector(addr: u32) -> bool {
    ((DATA_BASE..LIB_END).contains(&addr) || (LIB_START..R1[0]).contains(&addr))
        && addr.is_multiple_of(4096)
}
/// # Safety
/// Foreground NOR owner after a successful mount. IDs are slot*2 + copy.
pub unsafe fn read_detail(id: u8, data: &mut [u8; DETAIL_SIZE]) -> bool {
    if id >= COPIES || !unsafe { MOUNTED } || controller().is_err() {
        return false;
    }
    let base = DATA_BASE + u32::from(id) * 4096;
    if stable(base, &mut data[..64]).is_err() || !matches!(&data[..4], b"OGS1" | b"OGEF" | b"OGP1")
    {
        return false;
    }
    let used = rig::used_bytes(data);
    stable(base + 64, &mut data[64..used]).is_ok() && rig::valid_record(id, data)
}
fn program_detail(id: u8, data: &[u8; DETAIL_SIZE]) -> Result<()> {
    if id >= COPIES || !rig::valid_record(id, data) {
        return Err(Code::Invalid);
    }
    let addr = DATA_BASE + u32::from(id) * 4096;
    geometry(probe()?)?;
    mutate(Op::Erase, addr, &[])?;
    let mut scratch = [0; PAGE];
    for i in (0..SECTOR).step_by(PAGE) {
        fetch(addr + i as u32, &mut scratch)?;
        if scratch != [255; PAGE] {
            return Err(Code::Verify);
        }
    }
    // Publish the header last. Skip erased pages in the unused gaps.
    let size = rig::used_bytes(data);
    for i in (0..size).step_by(PAGE).rev() {
        let page = &data[i..i + PAGE];
        if page.iter().all(|&v| v == 255) {
            continue;
        }
        let at = addr + i as u32;
        mutate(Op::Program, at, page)?;
        stable(at, &mut scratch)?;
        if scratch != page {
            return Err(Code::Verify);
        }
    }
    Ok(())
}
/// # Safety
/// Same exclusive foreground ownership as save. Only pass an inactive ID.
pub unsafe fn write_detail(id: u8, data: &[u8; DETAIL_SIZE]) -> bool {
    if let Err(e) = program_detail(id, data) {
        finish(e);
        false
    } else {
        true
    }
}

/// Inherit only device settings when no R2 settings have been saved yet.
/// Reading the old directory never publishes its generation or selects a
/// legacy patch, and the command guard forbids erasing any old sector.
/// # Safety
/// Only during startup, before the audio IRQ and after a successful mount.
pub unsafe fn previous_settings(
    inherit_controls: bool,
    p: &mut crate::gp180_play::Player,
) -> Option<opengp150_core::GlobalSettings> {
    use crate::gp180_play::RECORD;
    use opengp150_core::{GlobalSettings, PRESET_LEN, PresetScenes};
    if !unsafe { MOUNTED } {
        return None;
    }
    let mut bytes = [0; MAX];
    let entry = scan(&mut bytes, R1).ok()??;
    if entry.len != RECORD + 14
        || &bytes[..4] != b"ODP3"
        || &bytes[RECORD..RECORD + 4] != b"OGE1"
        || !opengp150_core::performance::rig::valid_directory(&bytes[RECORD..entry.len])
    {
        return None;
    }
    if inherit_controls {
        p.inherit_controls(&bytes[..RECORD]);
    }
    let id = bytes[RECORD + 13].checked_sub(1)?;
    let mut detail = [0; DETAIL_SIZE];
    stable(R1[1] + 4096 + 4096 * u32::from(id), &mut detail[..2048]).ok()?;
    if &detail[..4] != b"OGEF" || !rig::valid_record(id, &detail) {
        return None;
    }
    let at = 8 + PRESET_LEN + PresetScenes::WIRE_LEN;
    GlobalSettings::decode(&detail[at..at + GlobalSettings::WIRE_LEN])
}

// GP-180 only. Use the gaps before and after the R4 journals, inside
// the stock application extent. No GP-150 absolute addresses on this path.
const LIB_START: u32 = 0x37e000;
const LIB_END: u32 = 0x54c000;
const _: () = assert!(CODE + ITCM + 0x300000 + 2 <= LIB_START && LIB_END <= 0x54cf4c);
fn asset_extent(key: usize, copy: u8) -> Option<(u32, usize)> {
    let (sector, count) = rig::library::extent(key, copy)?;
    let split = (R1[0] - LIB_START) / 4096;
    let (base, end) = if sector < split {
        (LIB_START + sector * 4096, R1[0])
    } else {
        (DATA_END + (sector - split) * 4096, LIB_END)
    };
    (base + count as u32 * 4096 <= end).then_some((base, count * SECTOR))
}
/// # Safety
/// Only the foreground may access NOR after a successful mount.
pub unsafe fn read_asset(key: usize, copy: u8, offset: usize, dst: &mut [u8]) -> bool {
    let Some((base, cap)) = asset_extent(key, copy) else {
        return false;
    };
    offset <= cap
        && dst.len() <= cap - offset
        && unsafe { MOUNTED }
        && controller().is_ok()
        && stable(base + offset as u32, dst).is_ok()
}
fn program_asset(key: usize, copy: u8, header: &[u8; 128], data: &[u8]) -> Result<()> {
    let (base, cap) = asset_extent(key, copy).ok_or(Code::Invalid)?;
    if data.len() > cap - PAGE || !rig::library::valid_record(key, copy, header, data) {
        return Err(Code::Invalid);
    }
    geometry(probe()?)?;
    // Erase the publication page first. Verify all payload pages before
    // committing its header. The previous generation remains readable.
    for offset in (0..PAGE + data.len()).step_by(SECTOR) {
        mutate(Op::Erase, base + offset as u32, &[])?;
    }
    let mut page = [255; PAGE];
    let mut check = [0; PAGE];
    for (i, bytes) in data
        .chunks(PAGE)
        .enumerate()
        .map(|(i, b)| (i + 1, b))
        .chain(core::iter::once((0, &header[..])))
    {
        let at = base + (i * PAGE) as u32;
        page.fill(255);
        page[..bytes.len()].copy_from_slice(bytes);
        mutate(Op::Program, at, &page)?;
        stable(at, &mut check)?;
        if page != check {
            return Err(Code::Verify);
        }
    }
    Ok(())
}
/// # Safety
/// Exclusive foreground access. Pass only the inactive copy of a known slot.
pub unsafe fn write_asset(key: usize, copy: u8, header: &[u8; 128], data: &[u8]) -> bool {
    if let Err(e) = program_asset(key, copy, header, data) {
        finish(e);
        false
    } else {
        true
    }
}
