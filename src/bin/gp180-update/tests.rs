// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic GP-180 images and bootloader faults. No hardware or stock BIN required.
use super::*;
use opengp150::protocol::crc16_modbus;
use opengp150_core::bt_proto::crc32_ieee;
use serde_json::json;

fn put(raw: &mut [u8], at: usize, n: usize) {
    raw[at..at + 4].copy_from_slice(&(n as u32).to_le_bytes());
}

fn app_with_text(text_bytes: usize) -> Vec<u8> {
    let code_bytes = 8192;
    let first_len = code_bytes + e1::TRAILER;
    let mut app = vec![0; 40 + code_bytes];
    app[..8].fill(0xff);
    app[8..12].copy_from_slice(b"V013");
    for (at, value) in [
        (16, BASE as usize + 40),
        (20, first_len),
        (28, BASE as usize + 40 + first_len),
        (32, text_bytes),
        (36, e1::TEXT),
        (40, 0x2000_8000),
    ] {
        put(&mut app, at, value);
    }
    for i in 1..176 {
        put(&mut app, 40 + i * 4, 705);
    }
    app[770..794].copy_from_slice(&GP.elf_marker());
    app[810..810 + e1::STAGE.len()].copy_from_slice(e1::STAGE);
    let text = (0..text_bytes).map(|i| i as u8).collect::<Vec<_>>();
    app.extend_from_slice(b"S2C1");
    app.extend_from_slice(&(text.len() as u32).to_le_bytes());
    app.extend_from_slice(&crc32_ieee(&text).to_le_bytes());
    app.extend_from_slice(&text);
    app.extend_from_slice(&[0; 2]);
    app
}

fn raw() -> Vec<u8> {
    app_with_text(1024)
}

fn crc(b: &mut [u8]) {
    let value = crc16_modbus(&b[6..]);
    b[4..6].copy_from_slice(&value.to_be_bytes());
}

fn pack(r: &[u8]) -> Vec<u8> {
    let mut b = vec![0; 76];
    b[..4].copy_from_slice(b"HTFW");
    b[6] = 1;
    b[12..18].copy_from_slice(b"GP-180");
    b[28..36].copy_from_slice(&[b'V', 0, 1, 3, 3, 1, 1, 0]);
    b[56..58].copy_from_slice(&crc16_modbus(r).to_be_bytes());
    b[59] = 0x62;
    put(&mut b, 60, BASE as usize);
    for off in [36, 68, 72] {
        put(&mut b, off, r.len())
    }
    b.extend_from_slice(&lzo1x_compress(r));
    let n = b.len();
    put(&mut b, 8, n);
    crc(&mut b);
    b
}

fn checked(b: Vec<u8>) -> Result<Image> {
    let digest = sha256_hex(&b);
    Image::checked(b, &digest)
}

#[test]
fn rejects_inconsistent_or_excessive_lengths_before_unpacking() {
    let good = pack(&raw());
    for at in [8, 36, 68, 72] {
        for size in [0, 1, u32::MAX as usize] {
            let mut bad = good.clone();
            put(&mut bad, at, size);
            crc(&mut bad);
            assert!(checked(bad).is_err(), "accepted size {size} at {at}");
        }
    }
    for size in [0, 39, e1::MAX_RAW + 1, u32::MAX as usize] {
        let mut bad = good.clone();
        for at in [36, 68, 72] {
            put(&mut bad, at, size);
        }
        crc(&mut bad);
        assert!(checked(bad).is_err());
    }
    for len in [0, 8, 55, 72, 75, 76] {
        assert!(checked(good[..len].to_vec()).is_err());
    }
}

#[test]
fn rejects_truncated_or_padded_compressed_stream_even_with_fresh_header_crc() {
    let good = pack(&raw());
    for mut bad in [
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), &[0; 4]].concat(),
    ] {
        let len = bad.len();
        put(&mut bad, 8, len);
        crc(&mut bad);
        assert!(checked(bad).is_err());
    }
}

#[test]
fn e1_large_wire_roundtrip_wraps_nonzero_tags_and_keeps_block_order() {
    let raw = app_with_text(270 * 4096);
    let image = checked(pack(&raw)).unwrap();
    let mut fake = Fake::default();
    program(&mut fake, &image).unwrap();
    assert_eq!(fake.received, raw);
    assert_eq!(fake.log.iter().filter(|&&cmd| cmd == BLOCK).count(), 273);
    assert_eq!(fake.log.iter().filter(|&&cmd| cmd == SPEC).count(), 1);
    assert_eq!(&fake.log[fake.log.len() - 2..], &[VERIFY, FINISH]);
}

#[test]
fn e1_rejects_bad_descriptors_crc_nonstrict_vectors_and_stage_conflicts() {
    let app = app_with_text(1024);
    assert!(checked(pack(&app)).is_ok());
    for at in [
        20,
        28,
        32,
        36,
        810,
        40 + 8192,
        40 + 8196,
        40 + 8200,
        40 + 8204,
        app.len() - 1,
    ] {
        let mut bad = app.clone();
        bad[at] ^= 1;
        assert!(checked(pack(&bad)).is_err(), "accepted mutation at {at:#x}");
    }
    for value in [0, 8193, e1::TEXT + 1] {
        let mut bad = app.clone();
        put(&mut bad, 48, value);
        assert!(checked(pack(&bad)).is_err());
    }

    for tag in [e1::STAGE, GP.elf_marker().as_slice()] {
        let mut bad = app.clone();
        bad[850..850 + tag.len()].copy_from_slice(tag);
        assert!(checked(pack(&bad)).is_err());
    }
    for n in [0, 1, 10, e1::MAX_TEXT + 4] {
        assert!(checked(pack(&app_with_text(n))).is_err());
    }
}

#[test]
fn digest_model_target_header_and_vectors_mandatory() {
    let good = pack(&raw());
    assert!(Image::checked(good.clone(), &"0".repeat(64)).is_err());
    assert!(checked(good.clone()).is_ok());
    for at in [
        0, 6, 8, 12, 19, 28, 31, 32, 33, 34, 35, 36, 41, 57, 58, 59, 60, 61, 64, 68, 72,
    ] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        crc(&mut bad);
        assert!(checked(bad).is_err(), "BIN offset {at}");
    }
    for at in [
        0, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 60, 770, 786, 790, 810, 8400,
    ] {
        let mut bad = raw();
        bad[at] ^= 1;
        assert!(checked(pack(&bad)).is_err(), "app offset {at}");
    }
}

#[test]
fn no_other_devices_or_sessions() {
    let ok = json!({"_name":"GP-180","USBDeviceKeyVendorID":"0x84ef","USBDeviceKeyProductID":"0x0189",
        "USBDeviceKeyProductVersion":"0x0100"});
    let tree = |v: Vec<Value>| json!({"SPUSBHostDataType":[{"_items":v}]});
    assert!(check_usb(&tree(vec![ok.clone()])).is_ok());
    assert!(check_usb(&tree(vec![ok.clone(), ok.clone()])).is_err());
    for (k, v) in [
        ("_name", "GP-150"),
        ("USBDeviceKeyProductID", "0x0188"),
        ("USBDeviceKeyProductID", "0x0187"),
        ("USBDeviceKeyVendorID", "0x0000"),
        ("USBDeviceKeyProductVersion", "0x0101"),
    ] {
        let mut row = ok.clone();
        row[k] = json!(v);
        assert!(check_usb(&tree(vec![row])).is_err());
    }
    for at in 0..8 {
        let mut body = BOOT.to_vec();
        body[at] ^= 1;
        assert!(
            check_packet(
                SESSION,
                &Packet {
                    sub: 3,
                    cmd: SESSION,
                    body
                }
            )
            .is_err()
        );
    }
}

#[test]
fn offline_sequence_has_one_region_and_three_blocks() {
    let mut fake = Fake::default();
    program(&mut fake, &checked(pack(&raw())).unwrap()).unwrap();
    assert_eq!(
        fake.log,
        [SESSION, HEAD, SPEC, BLOCK, BLOCK, BLOCK, VERIFY, FINISH]
    );
    assert_eq!(fake.received, raw());
}

// Inject faults into the simulator used by --dry-run. Only change its queued
// reply once a complete command has arrived, never the outgoing request.
#[derive(Default)]
struct FaultWire {
    fake: Fake,
    deny: Option<u32>,
    drop_reply: Option<u32>,
    duplicate: Option<u32>,
    ack_tag: Option<u8>,
}

impl Wire for FaultWire {
    const SOURCE: &'static str = "TEST";

    fn send(&mut self, data: &[u8]) -> Result<()> {
        let before = self.fake.log.len();
        self.fake.send(data)?;
        if self.fake.log.len() == before {
            return Ok(());
        }
        let cmd = self.fake.log[before];
        let tag = self.fake.parser.last_packet_tag;
        let queue = &mut self.fake.rx;
        // The simulated reply is one transport ACK and one short packet.
        let reply = queue.pop_back().unwrap();
        if let Some(other) = self.ack_tag {
            *queue.back_mut().unwrap() = ack_sysex(other);
        }
        if self.drop_reply == Some(cmd) {
            return Ok(());
        }
        if self.deny == Some(cmd) {
            let sub = if matches!(cmd, HEAD | FINISH) {
                0x0c
            } else {
                0x0d
            };
            for frame in frames(sub, cmd, &[], tag, FRAME_SIZE_DEFAULT)? {
                queue.push_back(to_sysex(&frame)?);
            }
        } else {
            if self.duplicate == Some(cmd) {
                queue.push_back(reply.clone());
            }
            queue.push_back(reply);
        }
        Ok(())
    }

    fn receive(&mut self, wait: Duration) -> Result<Option<Vec<u8>>> {
        self.fake.receive(wait)
    }
}

#[test]
fn only_matching_transport_ack_for_optional_steps() {
    let image = checked(pack(&raw())).unwrap();
    for cmd in [HEAD, FINISH] {
        let mut wire = FaultWire {
            drop_reply: Some(cmd),
            ..Default::default()
        };
        assert!(program(&mut wire, &image).is_ok());
        let mut other = FaultWire {
            drop_reply: Some(cmd),
            ack_tag: Some(99),
            ..Default::default()
        };
        assert!(program(&mut other, &image).is_err());
        assert_eq!(other.fake.log.last(), Some(&cmd));
    }
}

#[test]
fn duplicate_boot_session_does_not_substitute_for_head() {
    for missing in [false, true] {
        let mut wire = FaultWire {
            duplicate: Some(SESSION),
            drop_reply: missing.then_some(HEAD),
            ack_tag: missing.then_some(99),
            ..Default::default()
        };
        assert_eq!(
            program(&mut wire, &checked(pack(&raw())).unwrap()).is_ok(),
            !missing
        );
        assert_eq!(wire.fake.log.contains(&SPEC), !missing);
    }
}

#[test]
fn duplicate_block_reply_stops_before_next_block() {
    let mut wire = FaultWire {
        duplicate: Some(BLOCK),
        ..Default::default()
    };
    assert!(program(&mut wire, &checked(pack(&raw())).unwrap()).is_err());
    assert_eq!(wire.fake.log, [SESSION, HEAD, SPEC, BLOCK, ABORT]);
    assert_eq!(wire.fake.received.len(), MODE2_FW_BLOCK_SIZE);
}

#[test]
fn no_retry_or_finalization_on_bad_or_missing_replies() {
    let image = checked(pack(&raw())).unwrap();
    for cmd in [HEAD, SPEC, BLOCK, VERIFY, FINISH] {
        let mut wire = FaultWire {
            deny: Some(cmd),
            ..Default::default()
        };
        assert!(program(&mut wire, &image).is_err());
        assert_eq!(wire.fake.log.iter().filter(|id| **id == cmd).count(), 1);
        if cmd != FINISH {
            assert!(!wire.fake.log.contains(&FINISH))
        }
        if cmd == HEAD {
            assert!(!wire.fake.log.contains(&SPEC))
        }
    }
    for cmd in [SESSION, SPEC, BLOCK, VERIFY] {
        let mut wire = FaultWire {
            drop_reply: Some(cmd),
            ..Default::default()
        };
        assert!(program(&mut wire, &image).is_err());
        assert!(!wire.fake.log.contains(&FINISH));
        if cmd == SESSION {
            assert_eq!(wire.fake.log, [SESSION, SESSION]);
        } else {
            assert_eq!(wire.fake.log.last(), Some(&ABORT));
        }
    }
}

#[test]
fn nonzero_wrong_command_and_missing_status_fail() {
    let pkt = |body: Vec<u8>| Packet {
        sub: 3,
        cmd: SPEC,
        body,
    };
    assert!(check_packet(SPEC, &pkt(vec![0x20, 0, 8, 0, 0, 0, 0, 0])).is_ok());
    for body in [
        vec![],
        vec![0x20, 0, 8, 0],
        vec![0x20, 0, 8, 0, 2, 0, 0, 0],
        vec![0x30, 0, 8, 0, 0, 0, 0, 0],
    ] {
        assert!(check_packet(SPEC, &pkt(body)).is_err());
    }
}
