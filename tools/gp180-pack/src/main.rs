// SPDX-License-Identifier: GPL-3.0-only
//! Offline GP-180 E2 packer. This tool has no device access or update path.

mod elf;
mod htfw;
mod sha256;

// Reuse upstream's dependency-free HTFW parser and LZO codec directly, without
// linking the desktop application. Keep formatting scoped to the host tool.
#[rustfmt::skip]
#[allow(dead_code, unused_imports)]
#[path = "../../../src/firmware.rs"]
mod firmware;
#[rustfmt::skip]
#[allow(dead_code, unused_imports, clippy::chunks_exact_to_as_chunks)]
#[path = "../../../src/protocol.rs"]
mod protocol;

use opengp150_core::Device;
use sha256::sha256_hex;
use std::{
    error::Error,
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const BOARD: Device = Device::Gp180;
const TRAILER: usize = 12;
const TEXT: usize = 0x8000_0000;
const MAX_TEXT: usize = 3 << 20;

const USAGE: &str = "gp180-pack --check-elf ELF
gp180-pack --app ELF RAW_APP
gp180-pack [--check] STOCK ELF BIN";

fn read(path: &OsStr, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(format!("file too large: {path:?}").into());
    }
    Ok(data)
}

fn output(path: &OsStr, expected: &[u8], check_only: bool) -> Result<()> {
    if !check_only {
        match File::create_new(path) {
            Ok(mut out) => {
                out.write_all(expected)?;
                out.sync_all()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    if read(path, expected.len())? != expected {
        return Err(
            format!("{path:?} differs from regenerated output; refusing to overwrite").into(),
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let (elf, stock, destination, check) = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        [flag, elf] if flag == "--check-elf" => (elf, None, None, true),
        [flag, elf, raw] if flag == "--app" => (elf, None, Some(raw), false),
        [flag, stock, elf, bin] if flag == "--check" => (elf, Some(stock), Some(bin), true),
        [stock, elf, bin] if !stock.as_encoded_bytes().starts_with(b"-") => {
            (elf, Some(stock), Some(bin), false)
        }
        _ => return Err(USAGE.into()),
    };

    let (itcm, text) = elf::segments_from_elf(&read(elf, 8 << 20)?)?;
    let app = htfw::application(&itcm, &text)?;
    let (kind, bytes) = if let Some(stock) = stock {
        (
            "HTFW V0.1.3",
            htfw::package(&read(stock, htfw::STOCK_LEN)?, &app)?,
        )
    } else {
        ("raw app", app)
    };
    if let Some(path) = destination {
        output(path, &bytes, check)?;
    }
    println!(
        "PASS GP-180 {kind} 0x62 @ {:#x}, ITCM {} B + {TRAILER} B seal, SDRAM {} B, {} B, SHA256 {}",
        htfw::APP,
        itcm.len(),
        text.len(),
        bytes.len(),
        sha256_hex(&bytes)
    );
    Ok(())
}
