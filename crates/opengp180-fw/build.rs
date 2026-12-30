// SPDX-License-Identifier: GPL-3.0-only

#[allow(dead_code)]
#[path = "../opengp150-core/src/drum_kit_data.rs"]
mod kit;

/// Decimate the existing mono CC0 drum hits independently to 24 kHz.
fn build_drums() {
    use kit::{DRUM_KIT_ULAW, DRUM_SAMPLE_RANGES, ULAW_TO_F32};
    // Symmetric 49-tap Blackman-windowed sinc, fc=10 kHz at 48 kHz,
    // normalized to unity in Q20. Integer taps keep host builds repeatable.
    const FIR: [i64; 49] = [
        0, -22, -48, 164, 390, -200, -1232, -482, 2348, 2708, -2638, -6881, 0, 11957, 8012, -14548,
        -22762, 8684, 43030, 14467, -64530, -73831, 81124, 320130, 436896, 320130, 81124, -73831,
        -64530, 14467, 43030, 8684, -22762, -14548, 8012, 11957, 0, -6881, -2638, 2708, 2348, -482,
        -1232, -200, 390, 164, -48, -22, 0,
    ];
    fn encode(pcm: i64) -> u8 {
        let mag = pcm.unsigned_abs().min(32635) + 0x84;
        let exp = mag.ilog2() - 7;
        let mantissa = ((mag >> (exp + 3)) & 15) as u8;
        !((u8::from(pcm < 0) << 7) | ((exp as u8) << 4) | mantissa)
    }
    let decode = ULAW_TO_F32.map(|s| (s * 32768.0).round() as i64);
    let mut bytes = Vec::with_capacity(DRUM_KIT_ULAW.len() / 2);
    for (off, len) in DRUM_SAMPLE_RANGES {
        assert_eq!(off as usize, bytes.len() * 2);
        assert!(len >= 2 && len % 2 == 0);
        let hit = &DRUM_KIT_ULAW[off as usize..(off + len) as usize];
        let mut padded = vec![0i64; hit.len() + FIR.len() - 1];
        for (dst, &code) in padded[FIR.len() / 2..].iter_mut().zip(hit) {
            *dst = decode[code as usize];
        }
        for window in padded.windows(FIR.len()).step_by(2) {
            let sum: i64 = window.iter().zip(FIR.iter()).map(|(s, c)| s * c).sum();
            bytes.push(encode((sum + (1 << 19)) >> 20));
        }
    }
    assert_eq!(bytes.len() * 2, DRUM_KIT_ULAW.len());
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(dir.join("gp180-drums.ulaw"), bytes).unwrap();
    println!("cargo:rerun-if-changed=../opengp150-core/src/drum_kit_data.rs");
    println!("cargo:rerun-if-changed=../opengp150-core/assets/drum_kit_cc0.ulaw");
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(gp180_board)");
    println!("cargo:rustc-cfg=gp180_board");
    build_drums();
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    if std::env::var("TARGET").unwrap() == "thumbv7em-none-eabihf" {
        println!("cargo:rustc-link-search={dir}");
        println!("cargo:rustc-link-arg=-Tlink.x");
    }
    println!("cargo:rerun-if-changed=link.x");
}
