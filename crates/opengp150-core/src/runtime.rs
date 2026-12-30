// SPDX-License-Identifier: GPL-3.0-only
//! Real-time policies shared by both boards. Drivers own DMA, USB queues,
//! clocks, the sample buffers, and the locks around foreground snapshots.
use crate::{
    AUDIO_BLOCK_SAMPLES as N, TunerState,
    dsp::{DspEngine, TUNER_DEC4_LEN, UsbFxLoopBlock, sanitize_meter_peak},
};

pub type StereoBlock = [[f32; N]; 2];

/// Recording trim. Unity at 80, with up to +6 dB of boost.
#[inline]
pub fn usb_rec_vol_to_gain(vol: u8) -> f32 {
    if vol <= 80 {
        vol as f32 * (1. / 80.)
    } else {
        1. + (vol.min(100) - 80) as f32 * 0.05
    }
}

/// Call with the local input already prepared (including any board trim).
#[inline]
pub fn reamp(
    left: &mut [f32; N],
    right: &mut [f32; N],
    playback: Option<(&[f32; N], &[f32; N])>,
    dry_monitor: bool,
) {
    if let Some((l, r)) = playback {
        left.copy_from_slice(l);
        right.copy_from_slice(r);
    } else if !dry_monitor {
        left.fill(0.);
        right.fill(0.);
    }
}

impl DspEngine {
    #[inline]
    pub fn meter_adc(&mut self, peak: f32, block: f32) -> f32 {
        self.raw_adc_peak = sanitize_meter_peak(peak);
        let block = sanitize_meter_peak(block);
        self.raw_adc_peak_hold_ui = self.raw_adc_peak_hold_ui.max(block);
        self.raw_adc_peak_hold_host = self.raw_adc_peak_hold_host.max(block);
        block
    }

    #[inline]
    pub fn tuner_source(&mut self, tuner: &TunerState, usb: &[f32; N]) {
        self.tuner_ext_input = tuner.enabled && tuner.input_src == 1;
        if self.tuner_ext_input {
            self.push_tuner_block(usb);
        }
    }
}

/// A caller copies the short decimated window under its audio guard, releases
/// that guard for the pitch search, then publishes only the result.
pub struct PitchWindow {
    sample_rate: u32,
    tuner: TunerState,
}
pub type Pitch = (f32, u8, i8, i8);
pub const TUNER_INTERVAL_MS: u32 = 40;

impl PitchWindow {
    pub fn capture(
        dsp: &DspEngine,
        tuner: &TunerState,
        samples: &mut [f32; TUNER_DEC4_LEN],
    ) -> Self {
        dsp.snapshot_tuner_decimated4(samples);
        Self {
            sample_rate: dsp.sample_rate,
            tuner: *tuner,
        }
    }
    pub fn detect(self, samples: &[f32; TUNER_DEC4_LEN]) -> Option<Pitch> {
        DspEngine::detect_pitch_decimated4_ext(
            samples,
            self.sample_rate,
            self.tuner.a4_hz,
            self.tuner.offset_cents,
            self.tuner.flat_semitones,
        )
    }
}

impl TunerState {
    /// Keep the last note across short gaps. Only a visible change needs a redraw.
    pub fn publish_pitch(&mut self, misses: &mut u8, pitch: Option<Pitch>) -> bool {
        let (freq, note, octave, cents) = if let Some(found) = pitch {
            *misses = 0;
            found
        } else {
            *misses = misses.saturating_add(1);
            if *misses < 8 {
                return false;
            }
            (0., 255, 0, 0)
        };
        let changed = (self.note_idx, self.octave, self.cents) != (note, octave, cents);
        self.freq_hz = freq;
        self.note_idx = note;
        self.octave = octave;
        self.cents = cents;
        changed
    }
}

/// The numeric states are part of the shared LCD protocol.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoopStatus {
    Off = 0,
    Waiting = 1,
    Live = 2,
    Interrupted = 3,
    Unsupported = 4,
}

pub struct UsbLoopOutput {
    status: LoopStatus,
    settled: u8,
    epoch: u32,
    last: [f32; 2],
}

impl Default for UsbLoopOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl UsbLoopOutput {
    pub const fn new() -> Self {
        Self {
            status: LoopStatus::Off,
            settled: 0,
            epoch: 0,
            last: [0.; 2],
        }
    }

    pub fn reset_stream(&mut self) {
        self.settled = 0;
    }

    pub fn status(&self) -> u8 {
        self.status as u8
    }

    /// Reject a return dequeued before a stream restart. Drain eight
    /// consecutive blocks of host PCM before opening the wet monitor.
    #[inline]
    pub fn process(
        &mut self,
        io: LoopStream<'_>,
        left: &mut [f32; N],
        right: &mut [f32; N],
        service: impl FnOnce(&mut [f32; N], &mut [f32; N], &mut UsbFxLoopBlock<'_>),
    ) {
        use LoopStatus::*;
        let same_stream = self.epoch == io.epoch;
        self.epoch = io.epoch;
        let valid = io.open && same_stream && io.returns.is_some();
        let ready = valid && self.settled >= 8 && io.supported;
        let mut insert = UsbFxLoopBlock::new(io.send, if ready { io.returns } else { None });
        service(left, right, &mut insert);
        let status = if !insert.visited() {
            Off
        } else if !io.supported && io.open {
            Unsupported
        } else if ready {
            Live
        } else if matches!(self.status, Live | Interrupted) {
            Interrupted
        } else {
            Waiting
        };
        if !io.supported {
            io.send.fill([0.; N]);
        }
        self.settled = if valid && io.supported && matches!(status, Waiting | Live | Interrupted) {
            self.settled.saturating_add(1)
        } else {
            0
        };
        self.render(status, left, right);
    }

    #[inline]
    pub fn idle(&mut self, left: &mut [f32; N], right: &mut [f32; N]) {
        self.reset_stream();
        self.render(LoopStatus::Off, left, right);
    }

    fn render(&mut self, status: LoopStatus, left: &mut [f32; N], right: &mut [f32; N]) {
        if !matches!(status, LoopStatus::Off | LoopStatus::Live) {
            left.fill(0.);
            right.fill(0.);
        }
        if self.status != status {
            for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
                let t = (i + 1) as f32 * (1. / N as f32);
                *l = self.last[0] * (1. - t) + *l * t;
                *r = self.last[1] * (1. - t) + *r * t;
            }
        }
        self.last = [left[N - 1], right[N - 1]];
        self.status = status;
    }
}

/// DMA owns the buffers. The return is absent on underrun.
pub struct LoopStream<'a> {
    pub epoch: u32,
    pub supported: bool,
    pub open: bool,
    pub returns: Option<&'a StereoBlock>,
    pub send: &'a mut StereoBlock,
}
