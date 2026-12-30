// SPDX-License-Identifier: GPL-3.0-only
//! Native GP-150 / GP-180 VTSI, 48 kHz. No NAM conversion, vendor code,
//! proprietary profile data or flash operations.
//!
//! Both official 1.1.1 packages have identical region 0x63. Index zero is
//! the first real effect. A separate directory entry zero denotes "None".
//! Profile data contains no name or effect ID. Always use its directory entry.
//!
//! Static format evidence (offsets relative to GP-180 region 0x64):
//! 0x5267c..0x52730 reads the VTSI descriptors, 0x51808..0x51ca0 places the
//! two IIRs around the pre-FIR and the oversampled saturator, then applies
//! the second FIR. 0x557e0..0x55947 identifies the positive/negative branch
//! parameters and the four-rate signal path. This implementation uses direct
//! time-domain FIRs and an independently evaluated exponential.
//!
//! Keep the profile and state outside the audio stack. On a profile change,
//! validate/load a spare profile off the audio thread, then switch atomically
//! and reset history. On error retain the previous profile and its state.

use crate::{crc16_modbus, simd_arm::fir_dot_f32};

pub const BANK_BASE: u32 = 0x0074_0000;
pub const PAGE_BYTES: usize = 4096;
pub const DIRECTORY_PAGES: usize = 3;
pub const HEADER_BYTES: usize = 16;
pub const ENTRY_BYTES: usize = 40;
pub const PROFILE_BYTES: usize = 0xa88;
pub const COUNT: u8 = 100;
pub const EFFECT_BASE: u32 = 0x0f00_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Index,
    Truncated,
    Directory,
    Empty,
    Slot,
    Effect,
    Magic,
    Length,
    Crc,
    Unsupported,
    Filter,
    Curve,
    Taps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    pub index: u8,
    pub slot: u16,
    pub effect_id: u32,
    pub name: [u8; 32],
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// The catalog rotates across three physical pages. Only logical page zero
/// contains the 101 entries (including None). A retired page starts F8 5A.
/// Capacity is a single byte, 125 in the factory image or 100 after format.
/// Bytes 13..15 are padding. See GP-180 1.1.1 ITCM 0xf198 and 0xf328.
pub fn is_active_header(b: &[u8]) -> bool {
    b.len() >= HEADER_BYTES
        && b[..2] == [0xfa, 0x5a]
        && b[4..12] == [0, 16, 3, 0, 40, 101, 0, 16]
        && matches!(b[12], 100 | 125)
}

/// As in the stock boot scan, a later active page takes precedence.
pub fn active_directory(headers: &[[u8; HEADER_BYTES]; DIRECTORY_PAGES]) -> Result<usize, Error> {
    headers
        .iter()
        .rposition(|b| is_active_header(b))
        .ok_or(Error::Directory)
}

impl CatalogEntry {
    /// Accept a directory page (or whole region) or one 40-byte record.
    /// A full directory additionally checks the page geometry.
    pub fn parse(bytes: &[u8], index: u8) -> Result<Self, Error> {
        if index >= COUNT {
            return Err(Error::Index);
        }
        let row = if bytes.len() == ENTRY_BYTES {
            bytes
        } else {
            if bytes.len() < PAGE_BYTES {
                return Err(Error::Truncated);
            }
            let page = if bytes.len() >= DIRECTORY_PAGES * PAGE_BYTES {
                let mut headers = [[0; HEADER_BYTES]; DIRECTORY_PAGES];
                for (h, page) in headers.iter_mut().zip(bytes.chunks_exact(PAGE_BYTES)) {
                    h.copy_from_slice(&page[..HEADER_BYTES]);
                }
                active_directory(&headers)?
            } else if bytes.len() == PAGE_BYTES && is_active_header(bytes) {
                0
            } else {
                return Err(Error::Directory);
            };
            let start = page * PAGE_BYTES + Self::entry_offset(index) as usize;
            &bytes[start..start + ENTRY_BYTES]
        };
        match row[0] {
            0 | 0xff => return Err(Error::Empty),
            0x5a => (),
            _ => return Err(Error::Directory),
        }
        let slot = u16::from_le_bytes([row[2], row[3]]);
        if row[1] != index + 1 || !(1..125).contains(&slot) {
            return Err(Error::Slot);
        }
        let effect_id = u32_at(row, 4);
        if effect_id != EFFECT_BASE + u32::from(index) {
            return Err(Error::Effect);
        }
        let mut name = [0; 32];
        name.copy_from_slice(&row[8..]);
        Ok(Self {
            index,
            slot,
            effect_id,
            name,
        })
    }

    pub const fn entry_offset(index: u8) -> u32 {
        HEADER_BYTES as u32 + (index as u32 + 1) * ENTRY_BYTES as u32
    }
    /// Offset relative to the start of the model region, not an XIP pointer.
    pub const fn offset(&self) -> u32 {
        (DIRECTORY_PAGES as u32 + self.slot as u32) * PAGE_BYTES as u32
    }
    pub const fn flash_addr(&self) -> u32 {
        BANK_BASE + self.offset()
    }
    pub fn label(&self) -> &str {
        crate::decode_cstr(&self.name)
    }
    pub fn payload<'a>(&self, region: &'a [u8]) -> Result<&'a [u8], Error> {
        let i = self.offset() as usize;
        region.get(i..i + PROFILE_BYTES).ok_or(Error::Truncated)
    }
}

/// Validated VTSI 1.1.1 layout. The two coefficient lists are stored in
/// chronological impulse-response order, independent of CPU endianness.
pub struct Profile {
    iir: [[f32; 5]; 2],
    curve: [f32; 4],
    input: [f32; 128],
    output: [f32; 512],
}

fn float(b: &[u8], i: usize) -> f32 {
    f32::from_bits(u32_at(b, i))
}
fn double(b: &[u8], i: usize) -> f64 {
    f64::from_bits(u64::from(u32_at(b, i)) | (u64::from(u32_at(b, i + 4)) << 32))
}

impl Profile {
    /// All-zero storage is silent, and is valid in a NOLOAD section after BSS clear.
    pub const fn zeroed() -> Self {
        Self {
            iir: [[0.; 5]; 2],
            curve: [0.; 4],
            input: [0.; 128],
            output: [0.; 512],
        }
    }
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut out = Self::zeroed();
        out.load(bytes)?;
        Ok(out)
    }
    /// No allocations, no large temporary copy. Never modify self on failure.
    pub fn load(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let b = bytes.get(..PROFILE_BYTES).ok_or(Error::Truncated)?;
        if bytes.len() > PAGE_BYTES {
            return Err(Error::Length);
        }
        if &b[..4] != b"VTSI" {
            return Err(Error::Magic);
        }
        if u32_at(b, 4) != PROFILE_BYTES as u32 || u32_at(b, 20) != 2560 {
            return Err(Error::Length);
        }
        if b[8..10] != crc16_modbus(&b[12..]).to_be_bytes() {
            return Err(Error::Crc);
        }
        if b[10..20] != [0; 10]
            || [
                u32_at(b, 120),
                u32_at(b, 124),
                u32_at(b, 128),
                u32_at(b, 132),
            ] != [0, 128, 128, 512]
        {
            return Err(Error::Unsupported);
        }

        let mut iir = [[0.; 5]; 2];
        for (i, c) in iir.iter_mut().enumerate() {
            for (j, v) in c.iter_mut().enumerate() {
                *v = double(b, 24 + 40 * i + 8 * j);
                if !v.is_finite() || v.abs() > 16. {
                    return Err(Error::Filter);
                }
            }
            // Strict second-order stability test for 1 + a1 z^-1 + a2 z^-2.
            if c[4].abs() >= 1. || 1. + c[4] - c[3].abs() <= 1e-8 || c[..3] == [0.; 3] {
                return Err(Error::Filter);
            }
        }
        let curve = core::array::from_fn(|i| float(b, 104 + 4 * i));
        for (i, &v) in curve.iter().enumerate() {
            if !v.is_finite() || v <= 0. || v > if i < 2 { 2. } else { 4096. } {
                return Err(Error::Curve);
            }
        }
        for range in [0..128, 128..640] {
            let mut norm = 0.;
            for i in range {
                norm += float(b, 136 + 4 * i).abs()
            }
            if !(1e-8..=4096.).contains(&norm) {
                return Err(Error::Taps);
            }
        }

        // Work with the first difference of the direct-form state. Near
        // DC, 1+a1+a2 is tiny. Form it once in f64 while loading, before
        // rounding the transformed recurrence to single precision for M7.
        self.iir = iir.map(|[b0, b1, b2, a1, a2]| {
            let k = 1. + a1 + a2;
            [b0, b0 + b1 + b2 - b0 * k, b0 * a2 - b2, k, a2].map(|x| x as f32)
        });
        self.curve = curve;
        for (i, tap) in self.input.iter_mut().chain(&mut self.output).enumerate() {
            *tap = float(b, 136 + 4 * i);
        }
        Ok(())
    }
}

// Compute 1-exp(-x) with a short polynomial on [-ln(2)/2, ln(2)/2].
// Keeping the small residual explicit avoids cancellation at quiet inputs.
#[inline(always)]
fn bend(x: f32) -> f32 {
    if x >= 17. {
        return 1.;
    }
    let k = (x * core::f32::consts::LOG2_E + 0.5) as u32;
    let r = x - k as f32 * core::f32::consts::LN_2;
    let scale = f32::from_bits((127 - k) << 23);
    let y = r * (1. - r * (0.5 - r * (1. / 6. - r * (1. / 24. - r * (1. / 120. - r / 720.)))));
    (1. - scale) + scale * y
}

/// Native Gain and Volume knobs (0..100, centre is unity, +/-24 dB).
pub fn gain_linear(value: u8) -> f32 {
    let db = (f32::from(value.min(100)) - 50.) * 0.48;
    let slope = 0.05 * core::f32::consts::LN_10;
    let down = 1. - bend(db.abs() * slope);
    if db > 0. { 1. / down } else { down }
}

/// Call once per 64-sample block, individually for input and output.
pub fn slew_gain(current: &mut f32, value: u8) -> f32 {
    *current += (gain_linear(value) - *current).clamp(-0.05, 0.05);
    *current
}

// Two polyphase halfband stages each way. Numerical allpass parameters
// correspond to the 48 kHz VTSI response. Each branch has its own memory.
const UP1: [f32; 7] = [
    0.045728147,
    0.3325011,
    0.66320205,
    0.93385583,
    0.16808754,
    0.5044857,
    0.80378085,
];
const UP2: [f32; 5] = [0.05423078, 0.39879698, 0.86291784, 0.19969958, 0.62109685];
const DOWN2: [f32; 4] = [0.07076595, 0.51316756, 0.2578531, 0.81731737];
const DOWN1: [f32; 6] = [
    0.054217525,
    0.38308734,
    0.74872094,
    0.19679797,
    0.5731364,
    0.9142937,
];

#[inline(always)]
fn allpass(mut x: f32, c: &[f32], state: &mut [f32]) -> f32 {
    for (&a, s) in c.iter().zip(state) {
        let y = *s + a * x;
        *s = x - a * y;
        x = y;
    }
    x
}

#[inline(always)]
fn up<const N: usize>(x: f32, c: &[f32; N], s: &mut [f32; N]) -> [f32; 2] {
    let split = N.div_ceil(2);
    [
        allpass(x, &c[..split], &mut s[..split]),
        allpass(x, &c[split..], &mut s[split..]),
    ]
}
#[inline(always)]
fn down<const N: usize>(pair: [f32; 2], c: &[f32; N], s: &mut [f32; N], prev: &mut f32) -> f32 {
    let even = allpass(pair[0], &c[..N / 2], &mut s[..N / 2]);
    let odd = allpass(pair[1], &c[N / 2..], &mut s[N / 2..]);
    let out = 0.5 * (even + *prev);
    *prev = odd;
    out
}

#[inline(always)]
fn iir(x: f32, c: &[f32; 5], z: &mut [f32; 2]) -> f32 {
    // z = [w(n-1), w(n-1)-w(n-2)]. The x1000 and /1000 in the
    // reference filter cancel. No double operations in the audio loop.
    let out = c[0] * x + c[1] * z[0] + c[2] * z[1];
    let delta = x - c[3] * z[0] + c[4] * z[1];
    z[0] += delta;
    z[1] = delta;
    out
}

#[inline(always)]
fn fir(x: f32, taps: &[f32], history: &mut [f32], t: usize) -> f32 {
    // Mirrored ring: newest sample first, one contiguous optimized dot product.
    let n = taps.len();
    let first = t.wrapping_neg() & (n - 1);
    history[first] = x;
    history[first + n] = x;
    fir_dot_f32(&history[first..first + n], taps)
}

pub struct State {
    front: [f32; 256],
    back: [f32; 1024],
    filter: [[f32; 2]; 2],
    up1: [f32; 7],
    up2: [f32; 5],
    down2: [f32; 4],
    down1: [f32; 6],
    prev: [f32; 2],
    pos: usize,
}

impl State {
    pub const fn zeroed() -> Self {
        Self {
            front: [0.; 256],
            back: [0.; 1024],
            filter: [[0.; 2]; 2],
            up1: [0.; 7],
            up2: [0.; 5],
            down2: [0.; 4],
            down1: [0.; 6],
            prev: [0.; 2],
            pos: 0,
        }
    }
    pub fn reset(&mut self) {
        *self = Self::zeroed();
    }

    /// Process the normalized mono signal at unity Gain and Volume.
    /// Apply user gain before this function and user volume after it.
    pub fn process(&mut self, p: &Profile, sample: f32) -> f32 {
        let input = if sample.is_finite() {
            sample.clamp(-16., 16.)
        } else {
            0.
        };
        let filtered = iir(input, &p.iir[0], &mut self.filter[0]);
        let pre = fir(filtered, &p.input, &mut self.front, self.pos);
        let mut middle = up(pre, &UP1, &mut self.up1);
        let [ap, an, kp, kn] = p.curve;
        for v in &mut middle {
            let mut high = up(*v, &UP2, &mut self.up2);
            for x in &mut high {
                *x = if *x > 0. {
                    ap * bend(kp * *x)
                } else {
                    -an * bend(-kn * *x)
                };
            }
            *v = down(high, &DOWN2, &mut self.down2, &mut self.prev[1]);
        }
        let shaped = down(middle, &DOWN1, &mut self.down1, &mut self.prev[0]);
        let filtered = iir(shaped, &p.iir[1], &mut self.filter[1]);
        let out = fir(filtered, &p.output, &mut self.back, self.pos);
        self.pos = self.pos.wrapping_add(1);
        if out.is_finite() { out } else { 0. }
    }

    pub fn process_block(&mut self, p: &Profile, block: &mut [f32]) {
        for x in block {
            *x = self.process(p, *x)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_crc(b: &mut [u8]) {
        let value = crc16_modbus(&b[12..PROFILE_BYTES]);
        b[8..10].copy_from_slice(&value.to_be_bytes());
    }

    // Synthetic identity FIRs and biquads. The suite script separately uses
    // the two local factory containers without embedding them at build time.
    fn test_record() -> [u8; PAGE_BYTES] {
        let mut b = [0; PAGE_BYTES];
        b[..4].copy_from_slice(b"VTSI");
        for (at, n) in [
            (4, PROFILE_BYTES as u32),
            (20, 2560),
            (124, 128),
            (128, 128),
            (132, 512),
        ] {
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        for i in [24, 64] {
            b[i..i + 8].copy_from_slice(&1f64.to_le_bytes())
        }
        for (i, n) in [
            (104, 0.1f32),
            (108, 0.2),
            (112, 10.),
            (116, 5.),
            (136, 1.),
            (648, 1.),
        ] {
            b[i..i + 4].copy_from_slice(&n.to_le_bytes());
        }
        update_crc(&mut b);
        b
    }

    #[test]
    fn rotated_directories_select_only_active_logical_page_zero() {
        let mut bank = [0xff; DIRECTORY_PAGES * PAGE_BYTES];
        let header = [
            0xfa, 0x5a, 0xff, 0xff, 0, 16, 3, 0, 40, 101, 0, 16, 125, 0, 0, 0,
        ];
        assert!(!is_active_header(&header[..15]));
        assert_eq!(CatalogEntry::parse(&bank, 0), Err(Error::Directory));
        for i in 0..DIRECTORY_PAGES {
            let page = &mut bank[i * PAGE_BYTES..][..PAGE_BYTES];
            page[..HEADER_BYTES].copy_from_slice(&header);
            if i != 0 {
                page[12..16].copy_from_slice(&[100, 0xff, 0xff, 0xff]);
            }
            let row = &mut page[CatalogEntry::entry_offset(0) as usize..][..ENTRY_BYTES];
            row[..4].copy_from_slice(&[0x5a, 1, i as u8 + 1, 0]);
            row[4..8].copy_from_slice(&EFFECT_BASE.to_le_bytes());
            let entry = CatalogEntry::parse(page, 0).unwrap();
            assert_eq!(entry.slot, i as u16 + 1);
            assert_eq!(CatalogEntry::parse(&bank, 0), Ok(entry));
        }
        bank[0] = 0xf8;
        bank[PAGE_BYTES] = 0xf8;
        let last = 2 * PAGE_BYTES;
        assert_eq!(CatalogEntry::parse(&bank, 0).unwrap().slot, 3);
        // Never fall back to a retired record when the current row is empty.
        bank[last + CatalogEntry::entry_offset(0) as usize] = 0;
        assert_eq!(CatalogEntry::parse(&bank, 0), Err(Error::Empty));
        for (offset, value) in [(0, 0xf8), (7, 1), (8, 0), (9, 99), (12, 0)] {
            let saved = bank[last + offset];
            bank[last + offset] = value;
            assert_eq!(CatalogEntry::parse(&bank, 0), Err(Error::Directory));
            bank[last + offset] = saved;
        }
    }

    #[test]
    fn slots_and_identity_are_checked() {
        let mut row = [0; ENTRY_BYTES];
        row[..4].copy_from_slice(&[0x5a, 100, 100, 0]);
        row[4..8].copy_from_slice(&(EFFECT_BASE + 99).to_le_bytes());
        row[8..16].copy_from_slice(b"Test #99");
        let entry = CatalogEntry::parse(&row, 99).unwrap();
        assert_eq!(entry.label(), "Test #99");
        assert_eq!(entry.flash_addr(), 0x7a7000);
        assert_eq!(entry.payload(&[]), Err(Error::Truncated));
        assert_eq!(CatalogEntry::parse(&row, 100), Err(Error::Index));
        assert_eq!(CatalogEntry::parse(&row, 0), Err(Error::Slot));
        row[4] = 1;
        assert_eq!(CatalogEntry::parse(&row, 99), Err(Error::Effect));
        row[2] = 125;
        assert_eq!(CatalogEntry::parse(&row, 99), Err(Error::Slot));
        row[0] = 0;
        assert_eq!(CatalogEntry::parse(&row, 99), Err(Error::Empty));
    }

    #[test]
    fn damaged_or_other_profiles_do_not_replace_the_active_model() {
        let b = test_record();
        let mut p = Profile::parse(&b[..PROFILE_BYTES]).unwrap();
        assert_eq!(p.load(&b[..PROFILE_BYTES - 1]), Err(Error::Truncated));
        for (where_, v, e) in [
            (0, *b"OPNM", Error::Magic),
            (0, *b"BMAN", Error::Magic),
            (4, [0; 4], Error::Length),
            (12, [1; 4], Error::Unsupported),
            (20, [0; 4], Error::Length),
            (124, [0; 4], Error::Unsupported),
            (132, [0; 4], Error::Unsupported),
            (104, f32::NAN.to_le_bytes(), Error::Curve),
            (112, 0f32.to_le_bytes(), Error::Curve),
            (648, [0; 4], Error::Taps),
            (136, f32::INFINITY.to_le_bytes(), Error::Taps),
        ] {
            let mut bad = b;
            bad[where_..where_ + 4].copy_from_slice(&v);
            update_crc(&mut bad);
            assert_eq!(p.load(&bad), Err(e));
        }
        let mut bad = b;
        bad[96..104].copy_from_slice(&1f64.to_le_bytes());
        assert_eq!(p.load(&bad), Err(Error::Crc));
        update_crc(&mut bad);
        assert_eq!(p.load(&bad), Err(Error::Filter));
        let mut a = State::zeroed();
        let mut c = State::zeroed();
        let reference = Profile::parse(&b).unwrap();
        for i in 0..512 {
            let x = if i == 0 { 0.5 } else { 0. };
            assert_eq!(a.process(&p, x), c.process(&reference, x));
        }
    }

    #[test]
    fn asymmetry_and_block_boundary() {
        let p = Profile::parse(&test_record()).unwrap();
        let mut a = State::zeroed();
        let mut b = State::zeroed();
        for x in [0f32, 0.15, -0.15, 0., 1., -1., 0.01] {
            let mut buf = [x; 256];
            for block in buf.chunks_mut(64) {
                a.process_block(&p, block);
            }
            for &y in &buf {
                assert_eq!(y, b.process(&p, x));
            }
            let target = if x > 0. {
                0.1 * bend(10. * x)
            } else {
                -0.2 * bend(-5. * x)
            };
            assert!((buf[255] - target).abs() < 1e-5, "{} <> {target}", buf[255]);
        }
        a.reset();
        for x in [f32::NAN, f32::INFINITY, 0.] {
            assert_eq!(a.process(&p, x), 0.)
        }
    }

    #[test]
    fn gain_and_volume_range() {
        assert_eq!(gain_linear(50), 1.);
        assert!((gain_linear(100) - 15.84893).abs() < 0.0001);
        assert!((gain_linear(0) - 0.06309573).abs() < 0.00001);
        let mut g = 1.;
        assert_eq!(slew_gain(&mut g, 100), 1.05);
        assert!((slew_gain(&mut g, 0) - 1.).abs() < 1e-6);
        assert_eq!(slew_gain(&mut g, 50), 1.);
    }
}
