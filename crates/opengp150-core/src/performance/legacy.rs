// SPDX-License-Identifier: GPL-3.0-only
//! Stereo 48 kHz processing for D5 presets. The caller owns both
//! the delay memory and filter state and can keep them in different regions.
use super::player::{COUNT, LEVEL, MASK, SNAP};
#[cfg(test)]
use super::player::{DEFAULT_ORDER, LOCAL};
use crate::{
    dsp::{BiquadState, SWITCH_FADE_SAMPLES},
    whitebox::{Halfband2xState, ToneStackChState, TriodeChState, adaa1_softclip},
};

/// A wrapping cycle counter and running totals in SNP, CAB, RVB order.
/// A host may supply a constant clock if timing is disabled.
pub struct Meter<'a, F> {
    pub ticks: F,
    pub totals: &'a mut [u32; 3],
}

impl<F: FnMut() -> u32> Meter<'_, F> {
    #[inline(always)]
    fn add(&mut self, index: usize, begin: u32) {
        let elapsed = (self.ticks)().wrapping_sub(begin);
        self.totals[index] = self.totals[index].wrapping_add(elapsed);
    }
}

const ECHO: usize = 16_384;
const CHORUS: usize = 1_024;
const ROOM: usize = 2_048;

/// Large delay buffers. Zero-initialize these in place on embedded targets.
pub struct History {
    chorus: [[f32; CHORUS]; 2],
    echo: [[f32; ECHO]; 2],
    room: [[f32; ROOM]; 4],
}

impl History {
    pub const EMPTY: Self = Self {
        chorus: [[0.; CHORUS]; 2],
        echo: [[0.; ECHO]; 2],
        room: [[0.; ROOM]; 4],
    };
}

#[inline(always)]
fn blend(dry: f32, wet: f32, mix: f32) -> f32 {
    dry + mix * (wet - dry)
}

#[inline(always)]
fn low(state: &mut f32, x: f32, coeff: f32) -> f32 {
    let v = blend(*state, x, coeff);
    *state = if v.abs() < 1e-20 { 0. } else { v };
    *state
}

#[inline(always)]
fn slew(v: &mut f32, to: f32) {
    const STEP: f32 = 1. / SWITCH_FADE_SAMPLES as f32;
    *v += (to - *v).clamp(-STEP, STEP);
}

#[inline(always)]
fn saturate(x: f32) -> f32 {
    // Rational tanh approximation, flat slope at +/-3.
    let y = x.clamp(-3., 3.);
    let sq = y * y;
    y * (27. + sq) / (27. + 9. * sq)
}

fn limit(x: f32) -> f32 {
    // Unity gain below -6 dBFS. Smooth knee and a little DAC headroom.
    let over = (x.abs() - 0.5).max(0.);
    x.signum() * (x.abs().min(0.5) + 0.36 * over / (0.36 + over))
}

#[derive(Copy, Clone)]
struct Channel {
    pre: f32,
    amp_tone: f32,
    wah_low: f32,
    wah_bp: f32,
    bass: f32,
    treble: f32,
    os: Halfband2xState,
    prev_u: f32,
    prev_f1: f32,
    tube: TriodeChState,
    tone_stack: ToneStackChState,
    sag: f32,
    dc: f32,
    cab_res: BiquadState,
    cab_presence: BiquadState,
    cone: [f32; 2],
    tilt: f32,
}

impl Channel {
    const EMPTY: Self = Self {
        pre: 0.,
        amp_tone: 0.,
        wah_low: 0.,
        wah_bp: 0.,
        bass: 0.,
        treble: 0.,
        os: Halfband2xState::zeroed(),
        prev_u: 0.,
        prev_f1: 0.,
        tube: TriodeChState::zeroed(),
        tone_stack: ToneStackChState::zeroed(),
        sag: 0.,
        dc: 0.,
        cab_res: BiquadState::zeroed(),
        cab_presence: BiquadState::zeroed(),
        cone: [0.; 2],
        tilt: 0.,
    };

    #[inline(always)]
    fn stage(
        &mut self,
        id: u8,
        mut x: f32,
        on: &[f32; COUNT],
        p: &[f32; COUNT],
        b: &[f32; COUNT],
        c: &[f32; COUNT],
    ) -> f32 {
        match id {
            1 => {
                // Boost into a gently saturating preamp. Keep the bass shelf below
                // 160 Hz out of the clipping stages to avoid low-string intermodulation.
                let pre_low = low(&mut self.pre, x, 0.021);
                let boost = x + 7.5 * p[1] * (x - (0.04 + 0.96 * b[1]) * pre_low);
                x = blend(x, (2. * c[1]) * 0.46 * saturate(2.2 * boost), on[1]);

                x
            }
            2 => {
                // State-variable bandpass with a 335..2300 Hz pedal sweep.
                let f = 0.044 + 0.256 * p[2] * p[2];
                self.wah_low += f * self.wah_bp;
                self.wah_bp += f * (x - self.wah_low - (0.46 - 0.36 * b[2]) * self.wah_bp);
                x = blend(x, 0.23 * x + 0.72 * self.wah_bp, on[2] * c[2]);

                x
            }
            3 => {
                // A -45 dBFS guitar still needs to reach the diode knee.
                // OpenGP150's halfband FIR and
                // antiderivative clipper run at 96 kHz to reduce folded harmonics.
                let tight = x - 0.69 * low(&mut self.bass, x, 0.034);
                let gain = 14. + p[3] * (410. + 115. * p[3]);
                let (a, sub) = self.os.upsample(tight * gain);
                let a = adaa1_softclip(a, &mut self.prev_u, &mut self.prev_f1);
                let sub = adaa1_softclip(sub, &mut self.prev_u, &mut self.prev_f1);
                let clipped = self.os.downsample(a, sub) * (0.15 - 0.096 * p[3]);
                x = blend(
                    x,
                    (2. * c[3]) * low(&mut self.treble, clipped, 0.08 + 0.72 * b[3]),
                    on[3],
                );

                x
            }
            4 => {
                // OpenGP150 asymmetric 12AX7 stage. Grid bias, cathode bypass,
                // capacitive coupling and Miller rolloff all have their own memory.
                let drive = 1.1 + p[4] * (2.5 + 64. * p[4] * p[4]);
                let plate = self
                    .tube
                    .process_fast(x, drive, 1., 1., 0.041, 0.52, 0.0036, 0.74, 0.17);
                let stack = self.tone_stack.process_fast(
                    plate,
                    0.018,
                    0.077,
                    0.316,
                    0.97,
                    0.84 + 0.32 * on[3],
                    1.12,
                    1.,
                );
                // Power stage sag has a short attack, a slower recovery and a
                // separate level trim when the distortion pedal is driving the amp.
                let rate = if stack.abs() > self.sag {
                    0.004
                } else {
                    0.00024
                };
                low(&mut self.sag, stack.abs(), rate);
                let power = saturate(stack * (1.25 - 0.34 * self.sag.min(1.)));
                let level = (0.24 + 0.42 * (1. - p[4]) * (1. - p[4])) * (1. - 0.53 * on[3]);
                let v = power - low(&mut self.dc, power, 0.002);
                let body = low(&mut self.amp_tone, v, 0.12);
                let colored = v + (b[4] - 0.5) * (1.7 * (v - body) - 0.55 * body);
                x = blend(x, (2. * c[4]) * level * colored, on[4]);

                x
            }
            5 => {
                // Cabinet resonance at 78 Hz, presence at 2 kHz and two low-pass poles.
                let hp = self
                    .cab_res
                    .process(x, 0.9953546, -1.9907092, 0.9953546, -1.9906573, 0.99076104);
                let peak = self
                    .cab_presence
                    .process(hp, 1.0369302, -1.7179412, 0.7416134, -1.7179412, 0.7785436);
                let tone = 0.64 - 0.45 * p[5];
                let cone = low(&mut self.cone[0], hp + (2. * b[5]) * (peak - hp), tone);
                x = blend(x, low(&mut self.cone[1], cone, tone), on[5] * c[5]);

                x
            }
            6 => {
                // Tilt about 750 Hz. Centre is flat. Both shelves retain polarity.
                let lo = low(&mut self.tilt, x, 0.094);
                let tilt = 2. * p[6] - 1.;
                let shelves = 1.6 * ((b[6] - 0.5) * lo + (c[6] - 0.5) * (x - lo));
                x + on[6] * (shelves + tilt * ((1.20 + 0.35 * tilt) * (x - lo) - 0.84 * lo))
            }
            _ => x,
        }
    }
}

/// Local state for one continuously running stereo chain.
pub struct Chain {
    channel: [Channel; 2],
    index: usize,
    phase: u32,
    stereo: bool,
    repeat: [f32; 2],
    damp: [f32; 4],
    wet: f32,
    gate: f32,
    peak: f32,
    balance: f32,
    on: [f32; COUNT],
    param: [f32; COUNT],
    local: [[f32; COUNT]; 2],
    ready: bool,
    taps: [u8; 2],
    crossfade: f32,
}

impl Chain {
    pub const EMPTY: Self = Self {
        channel: [Channel::EMPTY; 2],
        index: 0,
        phase: 0,
        stereo: false,
        repeat: [0.; 2],
        damp: [0.; 4],
        wet: 0.,
        gate: 0.,
        peak: 0.,
        balance: 0.,
        on: [0.; COUNT],
        param: [0.; COUNT],
        local: [[0.; COUNT]; 2],
        ready: false,
        taps: [0; 2],
        crossfade: 0.,
    };

    /// Mute the native insert immediately after a profile overload.
    pub fn cut_snap(&mut self) {
        self.on[SNAP as usize] = 0.;
    }

    #[cfg(test)]
    fn frame(
        &mut self,
        h: &mut History,
        dry: [f32; 2],
        enabled: u16,
        params: &[u8; COUNT],
        bypass: bool,
    ) -> (f32, f32) {
        self.process_ordered(
            h,
            dry,
            enabled,
            params,
            bypass,
            &DEFAULT_ORDER,
            &LOCAL,
            |v| v,
            Meter {
                ticks: || 0,
                totals: &mut [0; 3],
            },
        )
    }

    /// Render one stereo frame, calling the native processor at the SNP
    /// position in the supplied order. The state belongs to this chain only.
    #[allow(clippy::too_many_arguments)]
    pub fn process_ordered(
        &mut self,
        h: &mut History,
        dry: [f32; 2],
        enabled: u16,
        params: &[u8; COUNT],
        bypass: bool,
        order: &[u8; COUNT],
        local: &[[u8; COUNT]; 2],
        mut snap: impl FnMut(f32) -> f32,
        mut meter: Meter<'_, impl FnMut() -> u32>,
    ) -> (f32, f32) {
        let dry = dry.map(|x| if x.is_finite() { x.clamp(-1., 1.) } else { 0. });
        for (row, target) in self.local.iter_mut().zip(local) {
            for (v, goal) in row.iter_mut().zip(target) {
                let normalized = (*goal).min(100) as f32 * 0.01;
                if self.ready {
                    slew(v, normalized)
                } else {
                    *v = normalized;
                }
            }
        }
        let [second, third] = &self.local;
        let time = local[0][8].min(100);
        if !self.ready {
            self.taps = [time, time];
            self.crossfade = 1.;
            self.ready = true;
        }
        // Swap two fixed delay taps at a smooth boundary, avoiding a
        // pitch sweep on parameter changes. Rapid changes are coalesced.
        if self.crossfade >= 1. && self.taps[1] != time {
            self.taps = [self.taps[1], time];
            self.crossfade = 0.;
        }
        slew(&mut self.crossfade, 1.);
        // Crossfade each routing change independently, including master bypass.
        for (i, &value) in params.iter().enumerate() {
            slew(&mut self.param[i], value.min(100) as f32 * 0.01);
            slew(&mut self.on[i], ((enabled >> i) & 1) as f32);
        }
        slew(
            &mut self.wet,
            if bypass || enabled & MASK == 0 {
                0.
            } else {
                1.
            },
        );
        let p = &self.param;
        let on = &self.on;
        let mut x = dry;
        // Stereo-linked peak gate with hysteresis, fast open and slow release.
        self.peak = (self.peak * 0.99965).max(dry[0].abs()).max(dry[1].abs());
        // Gate the measured 0.00162 peak idle signal even after a note.
        let threshold = 0.0007 + 0.032 * p[0] * p[0];
        if self.peak > threshold {
            low(
                &mut self.gate,
                1.,
                0.028 / (0.1 + 3.6 * second[0] * second[0]),
            );
        } else if self.peak < threshold * 0.76 {
            low(
                &mut self.gate,
                0.,
                0.0006 / (0.1 + 3.6 * third[0] * third[0]),
            );
        }
        let gain = blend(1., self.gate, on[0]);

        // Bring up soft clean notes and trim the heavily compressed path.
        // Link the envelope across channels and leave loud chords alone.
        let quiet = 0.01 / (0.01 + self.peak);
        let rate = if quiet * quiet < self.balance {
            0.025
        } else {
            0.0024
        };
        let trim = low(&mut self.balance, quiet * quiet, rate);
        // Apply the distortion trim early during a switch, before the
        // nonlinear stage reaches full gain. Avoid boosting its attack.
        let clean = (1. - on[3]) * (1. - on[3]);
        let balance = 1. + on[4] * trim * blend(-0.86, 3., clean * clean);

        // Stereo chorus. Parabolic, continuously sloped LFO at 0.36 Hz.
        let t = self.index;
        self.index = t.wrapping_add(1);
        self.phase = self
            .phase
            .wrapping_add(4_474 + (110_952. * second[7] * second[7]) as u32);
        let tri = 1. - (self.phase as f32 * (4. / 4_294_967_296.) - 2.).abs();
        let shift = 224. * third[7] * tri * (2. - tri.abs());
        for &id in order {
            match id {
                0 => {
                    x[0] *= gain;
                    x[1] *= gain;
                }
                1..=6 => {
                    let begin = if id == 5 { (meter.ticks)() } else { 0 };
                    let previous = x;
                    if !self.stereo && previous[0] != previous[1] {
                        self.channel[1] = self.channel[0];
                        self.stereo = true;
                    }
                    x[0] = self.channel[0].stage(id, previous[0], on, p, second, third);
                    x[1] = if self.stereo {
                        self.channel[1].stage(id, previous[1], on, p, second, third)
                    } else {
                        x[0]
                    };
                    if id == 5 {
                        meter.add(1, begin);
                    }
                    if id == 4 {
                        x[0] *= balance;
                        x[1] *= balance;
                    }
                }
                SNAP if on[10] > 0. => {
                    // Valeton NS Clone processes the left channel and duplicates the result.
                    let begin = (meter.ticks)();
                    let y = snap(x[0]);
                    meter.add(0, begin);
                    if y.is_finite() {
                        for v in &mut x {
                            *v = blend(*v, y.clamp(-4., 4.), on[10]);
                        }
                    }
                }
                LEVEL => {
                    let gain = blend(1., p[11], on[11]);
                    let pan = (2. * second[11] - 1.) * on[11];
                    let delta = on[11] * (third[11] - 0.5) * (x[0] - x[1]);
                    x[0] = (x[0] + delta) * gain * (1. - pan.max(0.));
                    x[1] = (x[1] - delta) * gain * (1. + pan.min(0.));
                }
                7 => {
                    for i in 0..2 {
                        let line = &mut h.chorus[i];
                        line[t & (CHORUS - 1)] = x[i];
                        let offset = 612. + if i == 0 { shift } else { -shift };
                        let whole = offset as usize;
                        let j = t.wrapping_sub(whole);
                        let voice = blend(
                            line[j & (CHORUS - 1)],
                            line[j.wrapping_sub(1) & (CHORUS - 1)],
                            offset - whole as f32,
                        );
                        x[i] = blend(x[i], voice, on[7] * p[7] * 0.64);
                    }
                }
                8 => {
                    // Filtered stereo cross-feedback delay, 307 and 333 ms.
                    let send = on[8] * self.wet;
                    let read = |line: &[f32; ECHO], max: usize| {
                        let at = |u: u8| {
                            line[t.wrapping_sub(960 + (max - 960) * u as usize / 100) & (ECHO - 1)]
                        };
                        if self.crossfade >= 1. {
                            at(self.taps[1])
                        } else {
                            blend(at(self.taps[0]), at(self.taps[1]), self.crossfade)
                        }
                    };
                    let a = low(&mut self.repeat[0], read(&h.echo[0], 14736), 0.33);
                    let b = low(&mut self.repeat[1], read(&h.echo[1], 15984), 0.33);
                    let feedback = 0.72 * third[8];
                    h.echo[0][t & (ECHO - 1)] = send * x[0] + feedback * b;
                    h.echo[1][t & (ECHO - 1)] = send * x[1] + feedback * a;
                    x[0] += on[8] * p[8] * 0.92 * a;
                    x[1] += on[8] * p[8] * 0.92 * b;
                }
                9 => {
                    let begin = (meter.ticks)();
                    // Four-line feedback delay network. The Hadamard matrix normalized
                    // by 1/2 preserves energy, damping and 0.77 feedback dissipate it.
                    for (i, delay) in [1277, 1429, 1711, 1999].into_iter().enumerate() {
                        low(
                            &mut self.damp[i],
                            h.room[i][t.wrapping_sub(delay) & (ROOM - 1)],
                            0.86 - 0.80 * third[9],
                        );
                    }
                    let [a, b, c, d] = self.damp;
                    let j = t & (ROOM - 1);
                    // Spectral norm at most 0.98 for the unnormalised Hadamard.
                    let decay = 0.28 + 0.21 * second[9];
                    let send = 0.34 * on[9] * self.wet;
                    h.room[0][j] = send * x[0] + decay * (a + b + c + d);
                    h.room[1][j] = send * x[1] + decay * (a - b + c - d);
                    h.room[2][j] = send * x[1] + decay * (a + b - c - d);
                    h.room[3][j] = -send * x[0] + decay * (a - b - c + d);
                    let mix = on[9] * p[9] * 0.58;
                    x[0] += mix * (a + c - d);
                    x[1] += mix * (b - d + a);
                    meter.add(2, begin);
                }
                _ => {}
            }
        }
        (
            blend(dry[0], limit(x[0]), self.wet),
            blend(dry[1], limit(x[1]), self.wet),
        )
    }
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
use self::std::println;
#[cfg(test)]
use alloc::{boxed::Box, vec, vec::Vec};

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(i: usize) -> f32 {
        let t = core::f32::consts::TAU * i as f32 / 48_000.;
        0.038 * ((110. * t).sin() + 0.63 * (660. * t).sin() + 0.51 * (3600. * t).sin())
    }

    #[test]
    fn dry_bypass_and_finite_input() {
        let mut chain = Chain::EMPTY;
        let mut history = Box::new(History::EMPTY);
        let mut process = |l, r, enabled, params: &[u8; COUNT], bypass| {
            chain.frame(&mut history, [l, r], enabled, params, bypass)
        };
        assert_eq!(
            process(f32::NAN, f32::INFINITY, 0, &[50; COUNT], false),
            (0., 0.)
        );
        assert_eq!(process(4., -3., 0, &[50; COUNT], false), (1., -1.));
        for i in 0..48_000 {
            let (l, r) = process(probe(i), -probe(i), 0, &[50; COUNT], false);
            assert_eq!((l, r), (probe(i), -probe(i)));
        }
        for i in 0..64_000 {
            let (l, r) = process(1., -1., 0xffff, &[255; COUNT], i >= 60_000);
            assert!(l.abs() <= 1. && r.abs() <= 1.);
            if i >= 60_384 {
                assert_eq!((l, r), (1., -1.));
            }
        }
    }

    #[test]
    fn stage_timing_wraps_and_snap_cut_stops_native_processing() {
        let mut chain = Chain::EMPTY;
        let mut history = Box::new(History::EMPTY);
        let mut totals = [u32::MAX - 1, 7, 11];
        let mut ticks = [u32::MAX - 1, 2, 19, 25, 38, 46].into_iter();
        let mut calls = 0;
        chain.process_ordered(
            &mut history,
            [0.; 2],
            1 << SNAP,
            &[50; COUNT],
            false,
            &DEFAULT_ORDER,
            &LOCAL,
            |v| {
                calls += 1;
                v
            },
            Meter {
                ticks: || ticks.next().unwrap(),
                totals: &mut totals,
            },
        );
        assert_eq!(calls, 1);
        assert_eq!(totals, [2, 13, 19]);
        assert!(chain.on[SNAP as usize] > 0.);
        chain.cut_snap();
        let mut ticks = [0, 3, 4, 9].into_iter();
        chain.process_ordered(
            &mut history,
            [0.; 2],
            0,
            &[50; COUNT],
            false,
            &DEFAULT_ORDER,
            &LOCAL,
            |_| panic!("native processor muted"),
            Meter {
                ticks: || ticks.next().unwrap(),
                totals: &mut totals,
            },
        );
        assert_eq!(totals, [2, 16, 24]);
    }

    #[test]
    fn every_knob_is_audible_and_bounded() {
        for fx in 0..10 {
            let mut a = Chain::EMPTY;
            let mut b = Chain::EMPTY;
            let mut ha = Box::new(History::EMPTY);
            let mut hb = Box::new(History::EMPTY);
            let mut delta = 0.;
            for i in 0..48_000 {
                let x = probe(i) * if fx == 0 { 0.12 } else { 1. };
                let (a_l, a_r) = a.frame(&mut ha, [x, 0.], 1 << fx, &[0; COUNT], false);
                let (b_l, b_r) = b.frame(&mut hb, [x, 0.], 1 << fx, &[100; COUNT], false);
                for sample in [a_l, a_r, b_l, b_r] {
                    assert!(sample.is_finite() && sample.abs() <= 0.861);
                }
                if i >= 24_000 {
                    delta += (a_l - b_l).abs();
                }
                if fx < 8 {
                    assert_eq!((a_r, b_r), (0., 0.));
                }
            }
            assert!(delta / 24_000. > 0.0001, "effect {fx}: delta {delta}");
        }
    }

    #[test]
    fn room_and_echo_first_reflections_and_decay_across_counter_wrap() {
        for (fx, first) in [(8, 14_736), (9, 1_277)] {
            let mut chain = Chain::EMPTY;
            chain.index = usize::MAX - 9000;
            let mut h = Box::new(History::EMPTY);
            let mut tail = 0.;
            for i in -1000..240_000 {
                let x = if i == 0 { 0.45 } else { 0. };
                let (l, r) = chain.frame(&mut h, [x, 0.], 1 << fx, &[100; COUNT], false);
                if i > 0 && i < first {
                    assert_eq!((l, r), (0., 0.));
                }
                if i == first {
                    assert!(l > 0.01);
                }
                if i > 220_000 {
                    tail += l.abs() + r.abs();
                }
            }
            assert!(tail < 0.001, "unexpected tail {tail} for effect {fx}");
        }
    }

    #[test]
    fn routing_ramp_and_master_bypass_are_smooth() {
        let mut chain = Chain::EMPTY;
        let mut h = Box::new(History::EMPTY);
        let mut prev = 0.1;
        for i in 0..10_000 {
            let mask = if i < 1000 || i >= 7000 { 0 } else { 2 };
            let bypass = (3000..5000).contains(&i);
            let (l, _) = chain.frame(&mut h, [0.1; 2], mask, &[100; COUNT], bypass);
            assert!((l - prev).abs() < 0.002, "discontinuity at {i}");
            prev = l;
            if i == 2000 || i == 6000 {
                assert!(l > 0.26);
            }
            if i == 4000 || i == 8000 {
                assert_eq!(l, 0.1);
            }
        }
    }

    #[test]
    fn all_blocks_survive_sweeps_and_full_scale() {
        let mut chain = Chain::EMPTY;
        let mut h = Box::new(History::EMPTY);
        for i in 0..240_000 {
            let left = if i % 2 == 0 { -1. } else { 1. };
            let right = (i as f32 * 0.12).sin();
            let mut params = [100; COUNT];
            params[2] = if (i / 385) % 2 == 0 { 100 } else { 0 };
            let (l, r) = chain.frame(&mut h, [left, right], 0x3ff, &params, false);
            assert!(l.abs() <= 1. && r.abs() <= 1.);
            if i >= 384 {
                assert!(l.abs() <= 0.861 && r.abs() <= 0.861);
            }
        }
    }

    const PATCHES: [(&str, u16, [u8; COUNT]); 3] = [
        (
            "CLEAN",
            0x3f3,
            [27, 30, 46, 36, 20, 38, 63, 38, 31, 20, 50, 100],
        ),
        (
            "CRUNCH",
            0x279,
            [27, 25, 58, 20, 46, 52, 38, 28, 29, 12, 50, 100],
        ),
        (
            "LEAD",
            0x37b,
            [30, 18, 65, 35, 52, 61, 55, 32, 38, 16, 50, 100],
        ),
    ];

    // Distortion is a ratio to the fundamental, independent of master gain.
    // Exact 200 Hz periods avoid spectral leakage. Exclude chorus and tails.
    fn measure(db: f32, mask: u16, params: &[u8; COUNT]) -> (f64, f32, f32) {
        const N: usize = 240;
        let mut chain = Chain::EMPTY;
        let mut h = Box::new(History::EMPTY);
        let amplitude = 10f32.powf(db / 20.);
        let mut cycle = [0f64; N];
        let mut energy = 0.;
        let mut peak: f32 = 0.;
        for i in 0..120 * N {
            let phase = core::f32::consts::TAU * (i % N) as f32 / N as f32;
            let dry = amplitude * phase.sin();
            let (wet, _) = chain.frame(&mut h, [dry; 2], mask & 0x7f, params, false);
            if i >= 100 * N {
                cycle[i % N] += wet as f64;
                energy += wet * wet;
                peak = peak.max(wet.abs());
            }
        }
        let harmonic = |order: usize| {
            let (mut a, mut b) = (0., 0.);
            for (i, &x) in cycle.iter().enumerate() {
                let phase = core::f64::consts::TAU * (i * order) as f64 / N as f64;
                a += x * phase.cos();
                b += x * phase.sin();
            }
            a * a + b * b
        };
        let thd = ((2..=20).map(harmonic).sum::<f64>() / harmonic(1)).sqrt();
        (thd, (energy / (20 * N) as f32).sqrt(), peak)
    }

    #[test]
    fn transitions_at_guitar_levels() {
        for (db, peak_limit) in [(-45., 0.16), (-36., 0.25), (-24., 0.35)] {
            let mut h = Box::new(History::EMPTY);
            let mut chain = Chain::EMPTY;
            let mut peak = 0f32;
            let mut jump = 0f32;
            let mut prev = 0.;
            let amp = 10f32.powf(db / 20.);
            for i in 0..144_000 {
                let (_, mask, params) = PATCHES[[0, 1, 2, 0, 2, 1][i / 24_000]];
                let dry = amp * (core::f32::consts::TAU * ((i % 240) as f32) / 240.).sin();
                let (l, r) = chain.frame(&mut h, [dry; 2], mask, &params, false);
                peak = peak.max(l.abs()).max(r.abs());
                jump = jump.max((l - prev).abs());
                prev = l;
            }
            println!("Preset transitions {db:.0} dBFS: peak {peak:.3} max step {jump:.4}");
            assert!(peak < peak_limit && jump < 0.052);
        }
    }

    #[test]
    fn distortion_and_preset_levels() {
        for db in [-45., -36., -24.] {
            let mut distortion = [0.; 3];
            let mut levels = [0f32; 3];
            for (i, (name, mask, params)) in PATCHES.iter().enumerate() {
                let (thd, rms, peak) = measure(db, *mask, params);
                println!(
                    "{name} {db:.0} dBFS peak: THD {:.2}%  RMS {rms:.5}  peak {peak:.5}",
                    thd * 100.
                );
                distortion[i] = thd;
                levels[i] = rms;
                assert!((0.015..0.2).contains(&rms) && peak < 0.35);
            }
            let [clean, crunch, lead] = distortion;
            assert!(clean < 0.065 && crunch > clean + 0.035 && lead > crunch + 0.11 && lead < 0.55);
            let max = levels.iter().copied().fold(0., f32::max);
            let min = levels.iter().copied().fold(1., f32::min);
            assert!(max / min < 2.2, "preset RMS mismatch {levels:?}");
        }
    }

    // A damped six-harmonic test signal at measured peak levels, followed
    // by an idle floor below the gate threshold. No hardware or recorded input.
    fn plucks(db: f32) -> Vec<f32> {
        let mut x = vec![0.; 48_000];
        for (i, s) in x.iter_mut().enumerate() {
            let t = (i % 24_000) as f32 / 48_000.;
            let freq = if i < 24_000 { 110. } else { 246.94 };
            let phase = core::f32::consts::TAU * freq * t;
            let contour = (1. - (-800. * t).exp()) * (-8. * t).exp();
            *s = contour
                * ((phase).sin()
                    + 0.48 * (2. * phase).sin()
                    + 0.34 * (3. * phase).sin()
                    + 0.17 * (5. * phase).sin()
                    + 0.12 * (10. * phase).sin()
                    + 0.08 * (16. * phase).sin());
        }
        let scale = 10f32.powf(db / 20.) / x.iter().fold(0f32, |s, v| s.max(v.abs()));
        for v in &mut x {
            *v *= scale;
        }
        x
    }

    fn render(input: &[f32], mask: u16, params: &[u8; COUNT]) -> Vec<[f32; 2]> {
        let mut chain = Chain::EMPTY;
        let mut h = Box::new(History::EMPTY);
        for _ in 0..1000 {
            chain.frame(&mut h, [0.; 2], mask, params, false);
        }
        input
            .iter()
            .map(|&v| {
                let (l, r) = chain.frame(&mut h, [v; 2], mask, params, false);
                assert!(l.is_finite() && r.is_finite() && l.abs() <= 0.861 && r.abs() <= 0.861);
                [l, r]
            })
            .collect()
    }

    #[test]
    fn wah_cab_and_eq_change_spectrum_at_low_level() {
        // Gain magnitude is insensitive to any phase shift or path latency.
        let gain_db = |bit: usize, knob: u8, hz: f32| {
            let input: Vec<_> = (0..9600)
                .map(|i| 0.00562 * (core::f32::consts::TAU * hz * i as f32 / 48_000.).sin())
                .collect();
            let out = render(&input, 1 << bit, &[knob; COUNT]);
            let dry = input[4800..].iter().map(|v| v * v).sum::<f32>();
            let wet = out[4800..].iter().map(|v| v[0] * v[0]).sum::<f32>();
            10. * (wet / dry).log10()
        };
        let low_wah = gain_db(2, 0, 340.) - gain_db(2, 100, 340.);
        let high_wah = gain_db(2, 100, 2300.) - gain_db(2, 0, 2300.);
        let cab = gain_db(5, 61, 1000.) - gain_db(5, 61, 7200.);
        let eq = gain_db(6, 63, 4000.) - gain_db(6, 63, 110.);
        println!(
            "At −45 dBFS: WAH low/high sweep {low_wah:.1}/{high_wah:.1} dB, CAB rolloff {cab:.1} dB, EQ tilt {eq:.1} dB"
        );
        assert!(low_wah > 12. && high_wah > 12. && cab > 9. && eq > 3.);
    }

    #[test]
    fn each_switch_changes_audio() {
        for db in [-45., -36., -24.] {
            let x = plucks(db);
            // Compare toggling one module in a real chain. Test the gate
            // separately with idle input after a note, not on a held tone.
            for (bit, name) in [
                "NR", "PRE", "WAH", "DST", "AMP", "CAB", "EQ", "MOD", "DLY", "RVB",
            ]
            .iter()
            .enumerate()
            {
                let (_, mask, params) = PATCHES[match bit {
                    3 => 1,
                    5 | 8 => 2,
                    _ => 0,
                }];
                let mut input = x.clone();
                if bit == 0 {
                    input.extend((0..48_000).map(|i| {
                        0.0015 * (core::f32::consts::TAU * 50. * i as f32 / 48_000.).sin()
                    }));
                }
                let m = if bit == 0 { 1 } else { mask };
                let off = render(&input, m & !(1 << bit), &params);
                let on = render(&input, m | (1 << bit), &params);
                let start = if bit == 0 { 72_000 } else { 0 };
                let mut energy = 0.;
                let mut delta = 0.;
                for (a, b) in off[start..]
                    .iter()
                    .flatten()
                    .zip(on[start..].iter().flatten())
                {
                    energy += a * a;
                    delta += (a - b) * (a - b);
                }
                let relative = (delta / energy).sqrt();
                println!(
                    "{name} {db:.0} dBFS: relative RMS delta {:.1}%",
                    relative * 100.
                );
                let min = [0.99, 0.75, 0.50, 0.30, 0.45, 0.25, 0.16, 0.22, 0.22, 0.085];
                assert!(relative >= min[bit], "{name} at {db} dBFS");
                if bit == 0 {
                    let max = on[..48_000]
                        .iter()
                        .flatten()
                        .map(|v| v.abs())
                        .fold(0., f32::max);
                    assert!(
                        max > 10f32.powf(db / 20.) * 0.75,
                        "gate failed to open for note"
                    );
                    assert!(
                        on[start..].iter().flatten().all(|v| v.abs() < 1e-6),
                        "idle leak"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    #[test]
    fn level_before_and_after_nonlinear_model() {
        let mut chain = Chain::EMPTY;
        let mut h = Box::new(History::EMPTY);
        let mut order = DEFAULT_ORDER;
        let mut p = [50; COUNT];
        let mut perform = |route: &[u8; COUNT], p: &[u8; COUNT]| {
            let mut out = (0., 0.);
            for _ in 0..4096 {
                out = chain.process_ordered(
                    &mut h,
                    [0.4, 0.1],
                    0xc00,
                    p,
                    false,
                    route,
                    &LOCAL,
                    |x| x * x,
                    Meter {
                        ticks: || 0,
                        totals: &mut [0; 3],
                    },
                );
            }
            out
        };
        let a = perform(&order, &p);
        order.swap(4, 11);
        let b = perform(&order, &p);
        assert!((a.0 - 0.08).abs() < 1e-5 && (b.0 - 0.04).abs() < 1e-5);
        assert!((a.0 - a.1).abs() < 1e-6);
        p[11] = 0;
        assert!(perform(&order, &p).0.abs() < 1e-5);
    }
}

#[cfg(test)]
mod local_tests {
    use super::*;

    // Compare every additional knob independently. Use asymmetric signals
    // for width/balance and a tail longer than two delay periods.
    #[test]
    fn secondary_and_tertiary_knobs_reach_audio() {
        fn render(id: usize, row: usize, value: u8) -> Vec<(f32, f32)> {
            let mut chain = Chain::EMPTY;
            let mut h = Box::new(History::EMPTY);
            let mut local = LOCAL;
            local[row][id] = value;
            let mut out = Vec::new();
            for t in 0..50_000 {
                let phase = t as f32 * core::f32::consts::TAU / 48000.;
                let env = if t < 6500 || (17_000..19_500).contains(&t) {
                    0.048
                } else {
                    0.0012
                };
                let x = env
                    * ((131. * phase).sin()
                        + 0.48 * (1143. * phase).sin()
                        + 0.21 * (3329. * phase).sin());
                let r = chain.process_ordered(
                    &mut h,
                    [x, -0.42 * x],
                    1 << id,
                    &[50; COUNT],
                    false,
                    &DEFAULT_ORDER,
                    &local,
                    |x| x,
                    Meter {
                        ticks: || 0,
                        totals: &mut [0; 3],
                    },
                );
                assert!(r.0.is_finite() && r.1.is_finite());
                out.push(r);
            }
            out
        }
        for id in 0..COUNT {
            if id == SNAP as usize {
                continue;
            } // native profile and output have their own tests
            for j in 0..2 {
                let lo = render(id, j, 10);
                let hi = render(id, j, 90);
                let error: f64 = lo
                    .iter()
                    .zip(&hi)
                    .map(|(a, b)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)) as f64)
                    .sum();
                let diff = (error / 100000.).sqrt();
                println!("block {id} knob {} RMS difference {diff:.9}", j + 2);
                assert!(diff > 1e-6, "block {id} knob {} has no effect", j + 2);
            }
        }
    }
}
