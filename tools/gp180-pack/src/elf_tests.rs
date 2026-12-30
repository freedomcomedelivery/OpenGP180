// SPDX-License-Identifier: GPL-3.0-only
//! A synthetic two-copy ARM ELF. No stock data.

use super::*;
use opengp150_core::Device;

const PH: usize = 52;
const SH: usize = PH + 4 * 32;
const ITCM: usize = 0x300;
const MARKER: usize = ITCM + 736;

fn put(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn arm_elf(device: Device) -> Vec<u8> {
    let mut e = vec![0; ITCM + 768 + 8];
    e[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (at, v) in [
        (16, 2u16),
        (18, 40),
        (40, 52),
        (42, 32),
        (44, 4),
        (46, 40),
        (48, 7),
        (50, 6),
    ] {
        e[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    put(&mut e, 20, 1);
    put(&mut e, 24, 705);
    put(&mut e, 28, PH as u32);
    put(&mut e, 32, SH as u32);
    put(&mut e, 36, 0x05000400);

    let xip = (ITCM + 768) as u32;
    for (i, (file, addr, size, mem, flags)) in [
        (ITCM as u32, 0, 768, 768, 5),
        (xip, 0x8000_0000, 8, 8, 5),
        (0, 0x2000_0000, 0, 128, 6),
        (0, 0x2020_0000, 0, 32, 6),
    ]
    .into_iter()
    .enumerate()
    {
        for (j, v) in [1, file, addr, addr, size, mem, flags, 4]
            .into_iter()
            .enumerate()
        {
            put(&mut e, PH + i * 32 + j * 4, v);
        }
    }
    let strtab = SH + 7 * 40;
    let mut name = 1;
    for (i, (section, kind, flags, addr, file, len)) in [
        (".vector_table", 1, 2, 0, ITCM as u32, 704),
        (".itcm", 1, 6, 704, ITCM as u32 + 704, 64),
        (".text", 1, 6, 0x8000_0000, xip, 8),
        (".bss", 8, 3, 0x2000_0000, 0, 128),
        (".ocram_dma", 8, 3, 0x2020_0000, 0, 32),
    ]
    .into_iter()
    .enumerate()
    {
        for (j, v) in [name as u32, kind, flags, addr, file, len]
            .into_iter()
            .enumerate()
        {
            put(&mut e, SH + (i + 1) * 40 + j * 4, v);
        }
        e[strtab + name..strtab + name + section.len()].copy_from_slice(section.as_bytes());
        name += section.len() + 1;
    }
    put(&mut e, SH + 6 * 40 + 4, 3);
    put(&mut e, SH + 6 * 40 + 16, strtab as u32);
    put(&mut e, SH + 6 * 40 + 20, name as u32);
    put(&mut e, ITCM, 0x2000_8000);
    for i in 1..176 {
        put(&mut e, ITCM + i * 4, 705);
    }
    e[ITCM + 704..ITCM + 706].copy_from_slice(&[0xfe, 0xe7]);
    e[ITCM + 708..ITCM + 708 + STAGE.len()].copy_from_slice(STAGE);
    e[MARKER..MARKER + device.elf_marker().len()].copy_from_slice(&device.elf_marker());
    e[xip as usize..].copy_from_slice(&[0x70, 0x47, 0, 0xbf, 0xfe, 0xe7, 0, 0]);
    e
}

#[test]
fn packs_initialized_data_after_text_and_rejects_bad_load_addresses() {
    let mut elf = arm_elf(BOARD);
    let (code, text) = segments_from_elf(&elf).unwrap();
    assert_eq!(code, elf[ITCM..ITCM + 768]);
    assert_eq!(text, elf[ITCM + 768..]);
    // Convert the fixture's DTCM BSS into a small initialized .data
    // segment with an alignment gap between .text and its load address.
    let sh = SH + 4 * 40;
    let ph = PH + 2 * 32;
    let names = SH + 6 * 40;
    let pos = word(&elf, names + 20);
    let name = word(&elf, names + 16) + pos;
    elf[name..name + 6].copy_from_slice(b".data\0");
    put(&mut elf, names + 20, (pos + 6) as u32);
    let off = elf.len();
    elf.extend_from_slice(&[1, 2, 3, 4]);
    for (at, val) in [
        (sh, pos),
        (sh + 4, 1),
        (sh + 16, off),
        (sh + 20, 4),
        (ph + 4, off),
        (ph + 12, TEXT + 12),
        (ph + 16, 4),
        (ph + 20, 4),
    ] {
        put(&mut elf, at, val as u32);
    }
    let mut expected = text;
    expected.extend_from_slice(&[0, 0, 0, 0, 1, 2, 3, 4]);
    assert_eq!(segments_from_elf(&elf).unwrap(), (code, expected));
    for (at, val) in [
        (ph + 12, TEXT + 4),
        (ph + 12, TEXT + 9),
        (ph + 12, TEXT + 64),
        (ph + 12, TEXT + MAX_TEXT),
        (ph + 24, 7),
        (ITCM + 4, TEXT + 1),
        (ITCM + 708, 0),
    ] {
        let mut bad = elf.clone();
        put(&mut bad, at, val as u32);
        assert!(segments_from_elf(&bad).is_err());
    }
}

#[test]
fn binds_profile_and_startup_abi_to_itcm() {
    let elf = arm_elf(BOARD);
    let (itcm, text) = segments_from_elf(&elf).unwrap();
    assert_eq!(itcm, elf[ITCM..ITCM + 768]);
    assert_eq!(text, elf[ITCM + 768..]);
    let mut other = arm_elf(Device::Gp150);
    assert!(segments_from_elf(&other).is_err());
    // Changing the ASCII name alone must leave the binary VID/PID and preset ID invalid.
    other[MARKER..MARKER + 16].copy_from_slice(&BOARD.elf_marker()[..16]);
    assert!(segments_from_elf(&other).is_err());
    for extra in [
        Device::Gp150.elf_marker().as_slice(),
        BOARD.elf_marker().as_slice(),
        STAGE,
    ] {
        let mut conflicting = itcm.clone();
        conflicting.extend_from_slice(extra);
        assert!(check_vectors(&conflicting, false).is_err());
    }
}

#[test]
fn rejects_bad_loads_vectors_truncation_and_memory_overflow() {
    let base = arm_elf(BOARD);
    for (at, value) in [
        (18, 0),
        (24, 707),
        (28, usize::from(u16::MAX)),
        (32, u32::MAX as usize),
        (36, 0),
        (PH + 4, 0),
        (PH + 8, 0x38000),
        (PH + 12, 0x38000),
        (PH + 16, 767),
        (PH + 20, 769),
        (PH + 24, 7),
        (PH + 28, 0),
        (PH + 32, 0),
        (PH + 32 + 12, TEXT + 4),
        (PH + 32 + 24, 7),
        (PH + 64 + 16, 1),
        (PH + 96 + 12, 0x20200020),
        (SH + 80 + 12, 708),
        (SH + 80 + 20, 0xffff_ffff),
        (ITCM, 0x20010000),
        (ITCM + 4, 704),
        (ITCM + 52, 769),
        (ITCM + 708, 0),
        (ITCM + 708 + 16, 0),
        (MARKER + 8, 0),
        (MARKER + 16, 0),
        (MARKER + 20, 0),
    ] {
        let mut bad = base.clone();
        put(&mut bad, at, value as u32);
        assert!(
            segments_from_elf(&bad).is_err(),
            "accepted mutation {at:#x}"
        );
    }
    for (i, limit) in [(2, 0x2008), (3, 0x4020)] {
        let mut bad = base.clone();
        put(&mut bad, PH + i * 32 + 20, limit);
        put(&mut bad, SH + (i + 2) * 40 + 20, limit);
        assert!(segments_from_elf(&bad).is_err());
    }
    for end in [0, 50, SH, ITCM, ITCM + 767] {
        assert!(segments_from_elf(&base[..end]).is_err());
    }
}

#[test]
fn validates_raw_application_and_startup_crc() {
    let (code, text) = segments_from_elf(&arm_elf(BOARD)).unwrap();
    let app = crate::htfw::application(&code, &text).unwrap();
    let seal = 40 + code.len();
    assert_eq!(&app[40..seal], code);
    assert_eq!(&app[seal..seal + 4], b"S2C1");
    assert_eq!(word(&app, seal + 4), text.len());
    assert_eq!(&app[seal + TRAILER..app.len() - 2], text);
    for at in [
        0,
        8,
        12,
        16,
        20,
        24,
        28,
        32,
        36,
        40,
        44,
        seal,
        seal + 4,
        seal + 8,
        seal + TRAILER,
        app.len() - 1,
    ] {
        let mut bad = app.clone();
        bad[at] ^= 1;
        assert!(
            crate::htfw::check_application(&bad, false).is_err(),
            "accepted mutation at {at}"
        );
    }
}

#[test]
fn sha256_and_stock_pinning() {
    assert_eq!(
        crate::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let (code, text) = segments_from_elf(&arm_elf(BOARD)).unwrap();
    let app = crate::htfw::application(&code, &text).unwrap();
    assert!(crate::htfw::package(&app, &app).is_err());
    let Some(dir) = std::env::var_os("OPENGP_STOCK_DIR") else {
        return;
    };
    let mut stock = std::fs::read(std::path::Path::new(&dir).join("GP-180.bin")).unwrap();
    let bin = crate::htfw::package(&stock, &app).unwrap();
    let package = crate::firmware::FirmwarePackage::parse(&bin).unwrap();
    assert_eq!(package.regions.len(), 1);
    assert_eq!(package.regions[0].data, app);
    stock[14] ^= 1;
    let crc = crate::protocol::crc16_modbus(&stock[6..]);
    stock[4..6].copy_from_slice(&crc.to_be_bytes());
    assert!(crate::htfw::package(&stock, &app).is_err());
}
