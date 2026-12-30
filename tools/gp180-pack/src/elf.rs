// SPDX-License-Identifier: GPL-3.0-only
//! Strict ELF checks for the GP-180 E2 linker layout and its E1 boot ABI.
use crate::{BOARD, MAX_TEXT, Result, TEXT, TRAILER};
use std::ops::Range;

// Match crates/opengp180-fw/link.x, including the 8 KiB limit on .data + .bss.
pub const MAX_ITCM: usize = 224 << 10;
const DTCM_BYTES: usize = 32 << 10;
const DTCM_DATA: usize = 8 << 10;
const DMA_BYTES: usize = 16 << 10;
const STAGE: &[u8] = b"OpenGP180-StageE1-ITCM";
const VECTORS: usize = 176 * 4;
const DTCM: usize = 0x2000_0000;
const DMA: usize = 0x2020_0000;
const OCRAM_BSS: usize = DMA + DMA_BYTES;
const SDRAM_BSS: usize = TEXT + (4 << 20);

fn half(b: &[u8], i: usize) -> usize {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as usize
}

fn word(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize
}

fn bytes(b: &[u8], i: usize, n: usize) -> Result<&[u8]> {
    b.get(i..i.checked_add(n).ok_or("file offset overflow")?)
        .ok_or_else(|| "truncated file".into())
}

fn disjoint(ranges: &mut Vec<Range<usize>>, range: Range<usize>) -> Result<()> {
    if ranges
        .iter()
        .any(|r| r.start < range.end && range.start < r.end)
    {
        return Err(format!("overlapping ELF ranges at {:#x}", range.start).into());
    }
    ranges.push(range);
    Ok(())
}

// E2 deliberately shares E1's ABI. Display strings and filenames are not
// identities. Reject conflicting board markers, unknown stages and duplicates.
fn markers(code: &[u8]) -> Result<()> {
    for (prefix, expected) in [
        (b"OPENGP:GP-".as_slice(), BOARD.elf_marker().as_slice()),
        (b"OpenGP180-Stage".as_slice(), STAGE),
    ] {
        let mut tags = code
            .windows(expected.len())
            .filter(|s| s.starts_with(prefix));
        if tags.next() != Some(expected) || tags.next().is_some() {
            return Err("expected a unique GP-180 profile and E1 boot ABI in ITCM".into());
        }
    }
    Ok(())
}

pub fn check_vectors(image: &[u8], stock: bool) -> Result<()> {
    if image.len() <= VECTORS || word(image, 0) != DTCM + DTCM_BYTES {
        return Err("missing vectors or invalid DTCM stack top".into());
    }
    let mut active = 0;
    for i in 1..176 {
        let ptr = word(image, i * 4);
        if stock && i != 1 && ptr == 0 {
            continue;
        }
        if ptr & 1 == 0 || !(VECTORS..image.len()).contains(&ptr) {
            return Err(format!("vector {i} is not an ITCM Thumb handler").into());
        }
        active += 1;
    }
    if active < 6 {
        return Err("insufficient active IRQ vectors".into());
    }
    if !stock {
        markers(&image[VECTORS..])?;
    }
    Ok(())
}

// Every allocated section must be accounted for by exactly one permitted
// PT_LOAD and vice versa. No ELF payload may alias headers or another payload.
pub fn segments_from_elf(elf: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let h = bytes(elf, 0, 52)?;
    if !h.starts_with(b"\x7fELF\x01\x01\x01")
        || (half(h, 16), half(h, 18), word(h, 20)) != (2, 40, 1)
        || word(h, 36) != 0x0500_0400
        || (half(h, 40), half(h, 42), half(h, 46)) != (52, 32, 40)
        || !(1..=9).contains(&half(h, 44))
        || !(3..=64).contains(&half(h, 48))
    {
        return Err("expected ARM EABI5 hard-float ELF32 executable".into());
    }
    let ph = bytes(elf, word(h, 28), half(h, 44) * 32)?;
    let sh = bytes(elf, word(h, 32), half(h, 48) * 40)?;
    let (programs, _) = ph.as_chunks::<32>();
    let (sections, _) = sh.as_chunks::<40>();
    let strtab = sections
        .get(half(h, 50))
        .ok_or("invalid ELF section string index")?;
    if word(strtab, 4) != 3 {
        return Err("bad ELF section string table".into());
    }
    let names = bytes(elf, word(strtab, 16), word(strtab, 20))?;
    let mut seen = Vec::new();
    let mut accounted = vec![0usize; programs.len()];
    let mut image = Vec::new();
    let mut text = Vec::new();
    let mut data = None;
    let mut allocated = Vec::new();
    let mut dma_bytes = 0;
    let mut ocram_bss_bytes = 0;
    for s in sections {
        if word(s, 8) & 2 == 0 || word(s, 20) == 0 {
            continue;
        }
        let name = names.get(word(s, 0)..).ok_or("invalid ELF section name")?;
        let name = &name[..name
            .iter()
            .position(|&c| c == 0)
            .ok_or("unterminated name")?];
        let (kind, flags, addr, off, size) = (
            word(s, 4),
            word(s, 8),
            word(s, 12),
            word(s, 16),
            word(s, 20),
        );
        let end = addr.checked_add(size).ok_or("section overflow")?;
        // LLD propagates SHF_GNU_RETAIN from Rust #[used] statics.
        let allowed = match (name, kind, flags & !0x20_0000, addr) {
            (b".vector_table", 1, 2, 0) => size == VECTORS,
            // LLD can propagate SHF_MERGE and SHF_STRINGS from input .rodata.
            (b".itcm", 1, 6 | 0x16 | 0x36, VECTORS) => end <= MAX_ITCM && size % 4 == 0,
            (b".text", 1, 6 | 0x16 | 0x36, TEXT) => size <= MAX_TEXT && size % 4 == 0,
            (b".data", 1, 3, DTCM) => size <= DTCM_DATA && size % 4 == 0,
            (b".bss", 8, 3, base) if base >= DTCM => end <= DTCM + DTCM_DATA && end % 8 == 0,
            (b".sdram_bss", 8, 3, SDRAM_BSS) => end <= SDRAM_BSS + (28 << 20) && size % 32 == 0,
            (b".ocram_dma", 8, 3, DMA) => size <= DMA_BYTES && size % 32 == 0,
            (b".ocram_bss", 8, 3, OCRAM_BSS) => end <= DMA + (512 << 10) && size % 32 == 0,
            _ => false,
        };
        if !allowed || seen.contains(&name) {
            return Err(format!(
                "unexpected, duplicate or oversized {} at {addr:#x}",
                String::from_utf8_lossy(name)
            )
            .into());
        }
        seen.push(name);
        disjoint(&mut allocated, addr..end)?;
        let index = programs
            .iter()
            .position(|p| {
                let base = word(p, 8);
                word(p, 0) == 1
                    && (base == word(p, 12) || name == b".data")
                    && base <= addr
                    && base
                        .checked_add(word(p, 20))
                        .is_some_and(|limit| end <= limit)
                    && if kind == 8 {
                        word(p, 16) == 0 && word(p, 24) == 6
                    } else if name == b".data" {
                        base == addr
                            && word(p, 4) == off
                            && word(p, 16) == size
                            && word(p, 20) == size
                            && word(p, 24) == 6
                    } else {
                        word(p, 16) == word(p, 20)
                            && word(p, 4).checked_add(addr - base) == Some(off)
                            && (word(p, 24) == 5 || (addr == 0 && word(p, 24) == 4))
                    }
            })
            .ok_or("section has no matching permitted PT_LOAD")?;
        accounted[index] += size;
        match name {
            b".ocram_dma" => dma_bytes = size,
            b".ocram_bss" => ocram_bss_bytes = size,
            b".text" => text.extend_from_slice(bytes(elf, off, size)?),
            b".data" => data = Some((word(&programs[index], 12), bytes(elf, off, size)?)),
            _ if kind == 1 => {
                image.resize(image.len().max(end), 0);
                image[addr..end].copy_from_slice(bytes(elf, off, size)?);
            }
            _ => (),
        }
    }
    let mut files = Vec::new();
    files.push(0..52);
    disjoint(&mut files, word(h, 28)..word(h, 28) + ph.len())?;
    disjoint(&mut files, word(h, 32)..word(h, 32) + sh.len())?;
    disjoint(&mut files, word(strtab, 16)..word(strtab, 16) + names.len())?;
    let mut virtual_mem = Vec::new();
    for (p, mut used) in programs.iter().zip(accounted) {
        // LLD may merge the two adjacent NOLOAD OCRAM sections into
        // one segment that includes the gap up to the 16 KiB MPU border.
        if dma_bytes != 0
            && ocram_bss_bytes != 0
            && word(p, 8) == DMA
            && word(p, 20) > OCRAM_BSS - DMA
            && used == dma_bytes + ocram_bss_bytes
        {
            used += OCRAM_BSS - DMA - dma_bytes;
        }
        if word(p, 0) == 0x6474_e551 && word(p, 16) == 0 && word(p, 20) == 0 && word(p, 24) == 6 {
            continue; // PT_GNU_STACK
        }
        let (off, size, align) = (word(p, 4), word(p, 16), word(p, 28));
        if word(p, 0) != 1
            || used == 0
            || used != word(p, 20)
            || !align.is_power_of_two()
            || off % align != word(p, 8) % align
        {
            return Err("unaccounted or misaligned ELF program segment".into());
        }
        let base = word(p, 8);
        let end = base.checked_add(used).ok_or("segment address overflow")?;
        disjoint(&mut virtual_mem, base..end)?;
        if !allocated.iter().any(|r| r.start == base) || !allocated.iter().any(|r| r.end == end) {
            return Err("PT_LOAD boundaries not accounted for by sections".into());
        }
        if size != 0 {
            let end = off.checked_add(size).ok_or("segment overflow")?;
            disjoint(&mut files, off..end)?;
        }
    }
    check_vectors(&image, false)?;
    if word(&image, 4) != word(h, 24) {
        return Err("reset vector does not match the ELF entry point".into());
    }
    if image.len() + TRAILER > MAX_ITCM || text.is_empty() {
        return Err("missing SDRAM text or no ITCM room for startup CRC".into());
    }
    // .data runs in DTCM, but its initial bytes load from SDRAM immediately
    // after .text. All other file-backed segments have identical LMA and VMA.
    if let Some((load, init)) = data {
        let end = TEXT + text.len();
        if !(end..=end + 31).contains(&load) || load % 4 != 0 || load + init.len() > TEXT + MAX_TEXT
        {
            return Err("expected .data load immediately after .text".into());
        }
        text.resize(load - TEXT, 0);
        text.extend_from_slice(init);
    }
    Ok((image, text))
}

#[cfg(test)]
#[path = "elf_tests.rs"]
mod tests;
