// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 boot format used by gp180-pack and OpenGP180 R5.
use opengp150_core::bt_proto::crc32_ieee;

pub const STAGE: &[u8] = b"OpenGP180-StageE1-ITCM";
pub const TRAILER: usize = 12;
pub const TEXT: usize = 0x8000_0000;
pub const MAX_TEXT: usize = 3 << 20;
pub const MAX_ITCM: usize = 224 << 10;
pub const MAX_RAW: usize = 40 + MAX_ITCM + MAX_TEXT + 2;
pub const MAX_BIN: usize = 4 << 20;
pub const JOURNAL: usize = 0x400000;
const _: () = assert!(0x38000 + MAX_RAW <= JOURNAL);

/// The ITCM reset code checks this record at __end_itcm before branching
/// into SDRAM. Return the executable part only, excluding the CRC record.
pub fn checked_code<'a>(first: &'a [u8], text: &[u8]) -> Result<&'a [u8], String> {
    if !(708 + TRAILER..=MAX_ITCM).contains(&first.len())
        || !(4..=MAX_TEXT).contains(&text.len())
        || first.len() % 4 != 0
        || text.len() % 4 != 0
    {
        return Err("invalid E1 ITCM or SDRAM length".into());
    }
    let (itcm, seal) = first.split_at(first.len() - TRAILER);
    if &seal[..4] != b"S2C1"
        || seal[4..8] != (text.len() as u32).to_le_bytes()
        || seal[8..12] != crc32_ieee(text).to_le_bytes()
    {
        return Err("missing startup record or SDRAM length/CRC32 mismatch".into());
    }
    Ok(itcm)
}
