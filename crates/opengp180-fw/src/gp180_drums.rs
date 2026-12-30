// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 uses the shared drum sequencer and voice mixer with a 24 kHz
//! copy of the local CC0 drum kit. Build-time decimation saves 95,760 B.
use core::{mem::MaybeUninit, ptr::addr_of_mut};
use opengp150_core::{DrumState, drum_kit_data::ULAW_TO_F32, drums::DrumEngine};

static KIT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gp180-drums.ulaw"));

#[inline(always)]
fn sample(pos: usize, end: usize) -> f32 {
    let i = pos >> 1;
    let a = ULAW_TO_F32[KIT[i] as usize];
    if pos & 1 == 0 {
        return a;
    }
    // Interpolate toward silence on the last half-sample of each hit.
    let b = if pos + 1 < end {
        ULAW_TO_F32[KIT[i + 1] as usize]
    } else {
        0.0
    };
    0.5 * (a + b)
}

// Only the audio ISR owns this slot. Startup clears .bss before enabling IRQs.
static mut ENGINE: MaybeUninit<DrumEngine> = MaybeUninit::uninit();
static mut READY: bool = false;

/// Add drums to an existing stereo mix. Keep the sequencer's stop fade.
///
/// # Safety
/// Call only from the single, non-reentrant GP-180 audio ISR after RAM init.
pub unsafe fn render(l: &mut [f32; 64], r: &mut [f32; 64], state: &DrumState, tone: u8) -> bool {
    let engine = unsafe {
        let slot = &mut *addr_of_mut!(ENGINE);
        if !READY {
            if !state.enabled || state.volume == 0 {
                return false;
            }
            slot.write(DrumEngine::new());
            READY = true;
        }
        slot.assume_init_mut()
    };
    if !state.enabled && engine.is_idle() {
        return false;
    }
    engine.process_stereo_block_with_reader(l, r, state, tone, sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengp150_core::{
        drum_kit_data::{DRUM_KIT_ULAW, DRUM_SAMPLE_RANGES},
        drums::DRUM_STYLE_COUNT,
    };

    #[test]
    fn decimated_hits_keep_length_energy_and_boundaries() {
        assert_eq!(KIT.len(), 95_760);
        assert_eq!(2 * KIT.len(), DRUM_KIT_ULAW.len());
        for (off, len) in DRUM_SAMPLE_RANGES {
            let (start, end) = (off as usize, (off + len) as usize);
            assert_eq!(sample(end - 1, end), 0.5 * sample(end - 2, end));
            let (mut reference, mut energy, mut cross) = (0.0, 0.0, 0.0);
            for p in start..end {
                let input = ULAW_TO_F32[DRUM_KIT_ULAW[p] as usize];
                let output = sample(p, end);
                assert!(output.abs() <= 1.0);
                reference += input * input;
                energy += output * output;
                cross += input * output;
            }
            assert!(
                energy > 0.2 * reference && energy < 1.1 * reference,
                "{off}"
            );
            assert!(cross > 0.6 * (reference * energy).sqrt(), "{off}");
        }
    }

    #[test]
    fn transport_and_voice_activity_match_all_shared_styles() {
        assert_eq!(DRUM_STYLE_COUNT, 16);
        for style in 0..DRUM_STYLE_COUNT {
            let (mut full, mut half) = (DrumEngine::new(), DrumEngine::new());
            let mut state = DrumState {
                enabled: true,
                style,
                bpm: 240,
                ..DrumState::default()
            };
            let mut energy = 0.0;
            let mut beats = 0;
            for block in 0..3200 {
                if block == 1000 {
                    state.bpm = 200;
                }
                let (mut l, mut r) = ([0.; 64], [0.; 64]);
                let hit = full.process_stereo_block_with_tone(&mut l, &mut r, &state, 50);
                l.fill(0.);
                r.fill(0.);
                assert_eq!(
                    half.process_stereo_block_with_reader(&mut l, &mut r, &state, 50, sample),
                    hit
                );
                assert_eq!(half.step_idx(), full.step_idx());
                assert_eq!(half.active_sample_mask(), full.active_sample_mask());
                beats += usize::from(hit);
                energy += l.iter().chain(r.iter()).map(|s| s * s).sum::<f32>();
            }
            assert!(energy.is_finite() && energy > 0.1 && beats >= 2, "{style}");
        }
    }

    #[test]
    fn isr_mixes_then_stops_without_muting_the_guitar() {
        // Only this test accesses the static engine.
        let block = |enabled, volume| {
            let (mut l, mut r) = ([0.1; 64], [-0.1; 64]);
            let state = DrumState {
                enabled,
                volume,
                style: 0,
                bpm: 120,
                ..DrumState::default()
            };
            unsafe { render(&mut l, &mut r, &state, 50) };
            l != [0.1; 64] || r != [-0.1; 64]
        };
        assert!(!block(false, 65));
        assert!(!block(true, 0));
        assert!((0..8).any(|_| block(true, 65)));
        for _ in 0..8 {
            block(false, 65);
        }
        assert!(!block(false, 65));
        assert!((0..8).any(|_| block(true, 65)));
    }
}
