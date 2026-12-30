// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 48 kHz SAI1 audio. Only the ISR owns ADC/DSP state and the
//! completed DMA halves. No allocation, LCD writes or I2C in the ISR.
use crate::{
    clocks, edma, gp180_engine as engine, gp180_fx, gp180_play::Player, hal, sai_codec as sai, usb1,
};
use core::{
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed},
};
use opengp150_core::{
    DrumState, USB_MODE_FX_LOOP,
    dsp::{DualAdcInput, FULL_SCALE_24_IN_32, NativeInsert, TrrsMicProcessor, trrs_mic_routing},
    runtime,
};

#[unsafe(link_section = ".ocram_dma")]
static mut RX: [i32; 768] = [0; 768];
#[unsafe(link_section = ".ocram_dma")]
static mut TX: [i32; 256] = [0; 256];
// Keep the interrupt's scratch space off the foreground stack. Only one
// DMA10 interrupt can be active on the GP-180's single Cortex-M7.
#[unsafe(link_section = ".sdram_bss")]
static mut INPUT: [i32; 384] = [0; 384];
#[unsafe(link_section = ".sdram_bss")]
static mut BUFFERS: [[f32; 64]; 9] = [[0.; 64]; 9];
#[unsafe(link_section = ".sdram_bss")]
static mut LOOP_BUS: engine::LoopBus = engine::LoopBus::new();
static mut MIC: TrrsMicProcessor = TrrsMicProcessor::new();
static PHONES: AtomicBool = AtomicBool::new(false);
static mut OUTPUT_LEVEL: f32 = 1.;
static mut REC_LEVEL: f32 = 1.;
static mut LAST_SAMPLE: [f32; 2] = [0.; 2];
static mut NODE_GAP: bool = false;
pub fn phones(present: bool) {
    PHONES.store(present, Relaxed);
}

static mut ADC: DualAdcInput = DualAdcInput::new();
static mut BT_GAIN: f32 = 0.0;
static MIX: AtomicU32 = AtomicU32::new(0);
static DRUM: AtomicU32 = AtomicU32::new(0);
static PROBE: AtomicU32 = AtomicU32::new(0);
static mut GAIN: f32 = 0.0;
static PARAMS: [AtomicU8; 12] = [const { AtomicU8::new(0) }; 12];
static LOCAL: [AtomicU8; 24] = [const { AtomicU8::new(0) }; 24];
static ORDER: [AtomicU8; 12] = [const { AtomicU8::new(0) }; 12];
static SNAP_OUT: AtomicU8 = AtomicU8::new(0);
// A time-limited 200 Hz internal reference for comparing CPU loads with and
// without the USB audio stream. Never sent to the analog DAC.
static TONE: AtomicBool = AtomicBool::new(false);
static mut PHASE: u32 = 0;
static mut SIN: f32 = 0.0;
static mut COS: f32 = 0.0;
unsafe fn reference() -> f32 {
    unsafe {
        if PHASE == 0 {
            SIN = 0.;
            COS = 0.005623413;
        }
        let v = SIN;
        SIN = v * 0.99965733 + COS * 0.026176948;
        COS = COS * 0.99965733 - v * 0.026176948;
        PHASE = (PHASE + 1) % 240;
        v
    }
}
static FULL: AtomicBool = AtomicBool::new(false);
static LAST: AtomicU32 = AtomicU32::new(0);
static HIGH: AtomicU32 = AtomicU32::new(0);
static LATE: AtomicU32 = AtomicU32::new(0);
static DSP: AtomicU32 = AtomicU32::new(0);
static DSP_MAX: AtomicU32 = AtomicU32::new(0);
static PEAKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static SNAP_BLOCKS: AtomicU32 = AtomicU32::new(0);
static SAI_ERRORS: AtomicU32 = AtomicU32::new(0);
static DMA_ERRORS: AtomicU32 = AtomicU32::new(0);
static USB_ACTIVE: AtomicU32 = AtomicU32::new(0);
pub fn costs() -> [u32; 11] {
    [
        BLOCKS.load(Relaxed),
        DSP.load(Relaxed),
        DSP_MAX.load(Relaxed),
        PEAKS[0].load(Relaxed),
        PEAKS[1].load(Relaxed),
        PEAKS[2].load(Relaxed),
        SNAP_BLOCKS.load(Relaxed),
        SAI_ERRORS.load(Relaxed),
        DMA_ERRORS.load(Relaxed),
        clocks::current_block_budget_cycles(),
        USB_ACTIVE.load(Relaxed),
    ]
}
static mut CONSECUTIVE: u8 = 0;
static OVERLOAD: AtomicBool = AtomicBool::new(false);
// Separate from the lifetime diagnostic peak. A single spike must not
// permanently pin AUTO at the highest supported clock.
static WINDOW_PEAK: AtomicU32 = AtomicU32::new(0);
pub fn window_peak() -> u32 {
    WINDOW_PEAK.load(Relaxed)
}
pub fn take_window_peak() -> u32 {
    WINDOW_PEAK.swap(0, Relaxed)
}
pub fn timing() -> [u32; 3] {
    [LAST.load(Relaxed), HIGH.load(Relaxed), LATE.load(Relaxed)]
}
pub fn overloaded() -> bool {
    OVERLOAD.swap(false, Relaxed)
}
pub fn full_probe(tone: bool) {
    FULL.store(true, Relaxed);
    TONE.store(tone, Relaxed);
    PROBE.store(5 * 750, Relaxed);
}
static SETTINGS: AtomicU32 = AtomicU32::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
static BLOCKS: AtomicU32 = AtomicU32::new(0);
static ERRORS: AtomicU32 = AtomicU32::new(0);
static DAC_PEAK: AtomicU32 = AtomicU32::new(0);
pub fn dac_peak() -> u32 {
    DAC_PEAK.swap(0, Relaxed)
}
static PEAK: AtomicU32 = AtomicU32::new(0);

// Bounded USB reamp for the Mac measurement tool. Even if the host
// disappears, the analog input is restored in five seconds at 48 kHz.
pub fn probe(enabled: bool) {
    TONE.store(false, Relaxed);
    FULL.store(false, Relaxed);
    PROBE.store(if enabled { 5 * 750 } else { 0 }, Relaxed);
}

pub fn counts() -> (u32, u32) {
    (BLOCKS.load(Relaxed), ERRORS.load(Relaxed))
}
pub fn take_peak() -> u8 {
    PEAK.swap(0, Relaxed) as u8
}
pub fn open(value: bool) {
    OPEN.store(value, Relaxed);
}

// Called only from thread mode with IRQs enabled. Publish one coherent patch
// including its parameters between two DMA blocks.
pub unsafe fn update(p: &Player, lib: &mut crate::gp180_profile::Library) {
    let patch = p.patch();
    unsafe {
        core::arch::asm!("cpsid i");
    }
    unsafe {
        lib.publish();
    }
    for (a, v) in ORDER.iter().zip(patch.order) {
        a.store(v, Relaxed);
    }
    SNAP_OUT.store(patch.output, Relaxed);
    for (a, &v) in LOCAL.iter().zip(patch.local.as_flattened()) {
        a.store(v, Relaxed);
    }
    for (a, v) in PARAMS.iter().zip(patch.params) {
        a.store(v, Relaxed);
    }
    MIX.store(
        u32::from_le_bytes([p.trim, p.usb, if p.bluetooth { p.bt_level } else { 0 }, 0]),
        Relaxed,
    );
    DRUM.store(
        u32::from_le_bytes([p.drum as u8, p.style, p.bpm, p.drum_level]),
        Relaxed,
    );
    SETTINGS.store(
        (p.status() & 0x0100_ffff) | (u32::from(p.volume) << 17),
        Relaxed,
    );
    unsafe {
        core::arch::asm!("cpsie i");
    }
}

pub unsafe fn start() -> u32 {
    unsafe {
        const RATE: u32 = 48_000;
        const MCLK: u32 = 24_576_000;
        edma::init();
        let codec = sai::init_codecs(clocks::current_cpu_hz(), MCLK, RATE, true);
        let flags = u32::from(codec.es7243e_found)
            | (u32::from(codec.es7243_alt_found) << 1)
            | (u32::from(codec.es8156_ok) << 2);
        if flags & 3 == 0 || flags & 4 == 0 {
            return flags;
        }
        // The external converter is clock master. Do not drive BCLK/LRCK on a failed probe.
        sai::init_sai1_i2s(MCLK, RATE, true, false);
        sai::start_sai1_edma(addr_of_mut!(TX).cast(), addr_of_mut!(RX).cast(), 256, 768);
        hal::nvic_enable_irq(10, 2, 0);
        flags
    }
}

#[unsafe(link_section = ".text.itcm_irq")]
pub unsafe extern "C" fn irq() {
    unsafe {
        let start = crate::gp180_board::get(0xe0001004);
        let budget = clocks::current_block_budget_cycles();
        edma::clear_interrupt(sai::SAI1_RX_EDMA_CH);
        edma::clear_interrupt(sai::SAI1_TX_EDMA_CH);
        hal::dsb();
        let sai_error = sai::clear_sai1_errors_if_set();
        let dma_error =
            edma::err_mask() & ((1 << sai::SAI1_RX_EDMA_CH) | (1 << sai::SAI1_TX_EDMA_CH)) != 0;
        if sai_error {
            SAI_ERRORS.fetch_add(1, Relaxed);
        }
        if dma_error {
            DMA_ERRORS.fetch_add(1, Relaxed);
        }
        let error = sai_error || dma_error;
        if error {
            ERRORS.fetch_add(1, Relaxed);
        }
        let r = if edma::channel_citer(sai::SAI1_RX_EDMA_CH) <= 384 {
            0
        } else {
            384
        };
        let t = if edma::channel_citer(sai::SAI1_TX_EDMA_CH) <= 128 {
            0
        } else {
            128
        };
        let src = addr_of_mut!(RX).cast::<i32>().add(r);
        let dst = addr_of_mut!(TX).cast::<i32>().add(t);
        let input = &mut *addr_of_mut!(INPUT);
        for (i, s) in input.iter_mut().enumerate() {
            *s = read_volatile(src.add(i));
        }
        let [dry, l, r, pb_l, pb_r, mic_l, mic_r, ch56_l, ch56_r] = &mut *addr_of_mut!(BUFFERS);
        let adc = &mut *addr_of_mut!(ADC);
        adc.process_block_sai6(input, dry);
        let out = usb1::uac2_out_active();
        let mode = engine::usb_mode();
        let loop_mode = mode == USB_MODE_FX_LOOP;
        let loop_bus = &mut *addr_of_mut!(LOOP_BUS);
        loop_bus.sync(loop_mode);
        pb_l.fill(0.);
        pb_r.fill(0.);
        let playback = if loop_mode {
            usb1::uac2_pop_loop_return(pb_l, pb_r)
        } else {
            out && usb1::uac2_pop_playback(pb_l, pb_r) != 0
        };
        let state = SETTINGS.load(Relaxed);
        let params = core::array::from_fn(|i| PARAMS[i].load(Relaxed));
        let order = core::array::from_fn(|i| ORDER[i].load(Relaxed));
        let local =
            core::array::from_fn(|j| core::array::from_fn(|i| LOCAL[j * 12 + i].load(Relaxed)));
        let mut snap = crate::gp180_profile::processor(params[10], SNAP_OUT.load(Relaxed));
        let volume = ((state >> 17) & 127) as f32 * 0.01;
        let [trim, usb, bt, _] = MIX.load(Relaxed).to_le_bytes();
        let mut bt_gain = BT_GAIN;
        let input_trim = trim as f32 * 0.02;
        let usb_gain = if mode >= 2 { 0. } else { usb as f32 * 0.01 };
        let probe = PROBE.load(Relaxed);
        if probe != 0 {
            PROBE.store(probe - 1, Relaxed);
        }
        let target = if OPEN.load(Relaxed) && !error && probe == 0 {
            volume * volume
        } else {
            0.0
        };
        let mut gain = GAIN;
        let mut peak = 0.0f32;
        let internal = probe != 0 && TONE.load(Relaxed);
        let begin_dsp = crate::gp180_board::get(0xe0001004);
        gp180_fx::reset_costs();
        let diagnostic = probe != 0 && !FULL.load(Relaxed);
        let enabled = if diagnostic {
            state as u16 & 0x7f
        } else {
            state as u16
        };
        let original = engine::original() && !diagnostic;
        let limited = original && engine::limited();
        for i in 0..64 {
            let x = if internal {
                reference()
            } else if probe != 0 {
                pb_l[i]
            } else {
                dry[i] * input_trim
            };
            peak = peak.max(x.abs());
            l[i] = x;
            r[i] = x;
        }
        let [running, style, bpm, drum_volume] = DRUM.load(Relaxed).to_le_bytes();
        let mut drum = DrumState {
            enabled: running != 0,
            style,
            bpm: bpm.into(),
            volume: drum_volume,
            sync: false,
            subdivision: 0,
        };
        let mut tone = 50;
        let mut phones_only = false;
        let mut mic_active = false;
        let mut mic_vol = 0;
        let mut mic_route = 0;
        let mut main_out = 0;
        let phones = PHONES.load(Relaxed);
        let mut native_cost = 0;
        let mut costs = [0; 3];
        let used_node = engine::audio(|node| {
            let d = &mut node.dsp;
            d.meter_adc(adc.raw_adc_peak, adc.raw_adc_block_peak);
            d.cpu_mhz = clocks::current_cpu_mhz();
            d.measured_cpu_pct =
                LAST.load(Relaxed) as f32 * (100. / clocks::current_display_budget_cycles() as f32);
            d.isr_cycles = LAST.load(Relaxed);
            d.isr_peak_cycles = HIGH.load(Relaxed);
            d.update_dynamic_ir_budget_for(d.isr_cycles, budget);
            d.no_cab_left = node.global.no_cab_left;
            d.no_cab_right = node.global.no_cab_right;
            OUTPUT_LEVEL = node.global.output_vol.min(100) as f32 / 80.;
            REC_LEVEL = runtime::usb_rec_vol_to_gain(node.global.usb_rec_vol);
            mic_active = node.global.hp_mode == 1 && node.global.trrs_mic_enabled && phones;
            mic_vol = node.global.trrs_mic_vol;
            mic_route = node.global.trrs_mic_route;
            main_out = node.global.main_out_mode;
            tone = node.global.drum_tone;
            phones_only = node.global.drum_phones_only;
            drum.sync = node.drum.sync;
            drum.subdivision = node.drum.subdivision;
            if mode == 2 && probe == 0 {
                runtime::reamp(
                    l,
                    r,
                    playback.then_some((&*pb_l, &*pb_r)),
                    node.global.reamp_dry_monitor,
                );
            }
            if limited {
                d.output_peak = 0.;
            } else if original {
                d.global_bypass = state & (1 << 24) != 0;
                d.tuner_source(&node.tuner, pb_l);
                let mut model = |left: &mut [f32], right: &mut [f32], route: u8| {
                    if enabled & (1 << 10) == 0 {
                        return;
                    }
                    let t = crate::gp180_board::get(0xe0001004);
                    for (a, b) in left.iter_mut().zip(right.iter_mut()) {
                        let sample = snap(if route == 2 { *b } else { *a });
                        if sample.is_finite() {
                            let y = sample.clamp(-4., 4.);
                            if route != 2 {
                                *a = y
                            }
                            if route != 1 {
                                *b = y
                            }
                        }
                    }
                    native_cost = crate::gp180_board::get(0xe0001004).wrapping_sub(t);
                };
                let ret = if loop_mode && playback {
                    Some([*pb_l, *pb_r])
                } else {
                    None
                };
                loop_bus.process(
                    node,
                    l,
                    r,
                    ret.as_ref(),
                    NativeInsert {
                        slot: 10,
                        process: &mut model,
                    },
                );
                costs = [native_cost, node.dsp.cab_cycles, node.dsp.reverb_cycles];
            } else {
                d.input_block_peak = peak;
                d.input_peak = peak.max(d.input_peak * 0.995);
            }
        })
        .is_some();
        if !original {
            for i in 0..64 {
                (l[i], r[i]) = gp180_fx::process_ordered(
                    l[i],
                    r[i],
                    enabled,
                    &params,
                    state & (1 << 24) != 0,
                    &order,
                    &local,
                    &mut snap,
                );
            }
            costs = gp180_fx::costs();
            if used_node {
                engine::audio(|n| n.dsp.record_final_output_peak(l, r));
            }
        }
        // A foreground model change can span a block. Fade to silence over
        // that block without substituting a dry signal or a different preset.
        let gap = original && (!used_node || limited);
        if gap || NODE_GAP {
            for i in 0..64 {
                let t = (i + 1) as f32 / 64.;
                let g = if gap { 0. } else { t };
                l[i] = LAST_SAMPLE[0] * (1. - t) + l[i] * g;
                r[i] = LAST_SAMPLE[1] * (1. - t) + r[i] * g;
            }
        }
        NODE_GAP = gap;
        LAST_SAMPLE = [l[63], r[63]];
        let elapsed = crate::gp180_board::get(0xe0001004).wrapping_sub(begin_dsp);
        DSP.store(elapsed, Relaxed);
        DSP_MAX.fetch_max(elapsed, Relaxed);
        if costs[0] != 0 {
            SNAP_BLOCKS.fetch_add(1, Relaxed);
        }
        for (peak, spent) in PEAKS.iter().zip(costs) {
            peak.fetch_max(spent, Relaxed);
        }
        if probe == 0 {
            let downbeat = if !phones_only || phones {
                crate::gp180_drums::render(l, r, &drum, tone)
            } else {
                ch56_l.fill(0.);
                ch56_r.fill(0.);
                crate::gp180_drums::render(ch56_l, ch56_r, &drum, tone)
            };
            if downbeat && used_node {
                engine::audio(|n| {
                    if n.looper.pending_rec_sync || n.looper.pending_play_sync {
                        n.looper_on_drum_bar_downbeat();
                    }
                });
            }
        }
        let mic = (&mut *addr_of_mut!(MIC)).process_block_sai6(
            input,
            mic_l,
            mic_r,
            mic_active && probe == 0,
            mic_vol,
        );
        let routes = trrs_mic_routing(mic_route, mode);
        let mut dac_max = 0u32;
        for i in 0..64 {
            // Reach an exact mute in finite time (stock 0x1eff8 uses a
            // 0.0004 step per sample). Keep D1's quadratic level taper.
            if target == 0. {
                gain = (gain - 0.0004).max(0.);
            } else {
                gain += (target - gain) * 0.0015;
            }
            bt_gain += (bt as f32 * 0.01 - bt_gain) * 0.0015;
            let monitor_mic = mic && routes.mix_to_dac;
            let mut a =
                l[i] + pb_l[i] * usb_gain + input[6 * i + 1] as f32 * (bt_gain / 2147483648.0);
            let mut b =
                r[i] + pb_r[i] * usb_gain + input[6 * i + 4] as f32 * (bt_gain / 2147483648.0);
            if monitor_mic {
                a += mic_l[i];
                b += mic_r[i];
            }
            if main_out == 1 {
                a = (a + b) * 0.5;
                b = a;
            } else if main_out == 2 {
                b = a;
            }
            let dac = |v: f32| {
                if probe != 0 || gain == 0. {
                    0
                } else {
                    ((v * gain * OUTPUT_LEVEL).clamp(-0.95, 0.95) * FULL_SCALE_24_IN_32) as i32
                }
            };
            let left = dac(a);
            let right = dac(b);
            dac_max = dac_max.max(left.unsigned_abs()).max(right.unsigned_abs());
            write_volatile(dst.add(2 * i), left);
            write_volatile(dst.add(2 * i + 1), right);
        }
        DAC_PEAK.fetch_max(dac_max, Relaxed);
        BT_GAIN = bt_gain;
        GAIN = gain;
        hal::dsb();
        let capture = usb1::uac2_in_active();
        USB_ACTIVE.store(
            (capture as u32) | ((out as u32) << 1) | ((internal as u32) << 2),
            Relaxed,
        );
        if capture {
            // D5 channels 3/4 remain the untrimmed DI and 5/6 the playback
            // return. FX Loop uses the original send/DI/wet channel layout.
            if loop_mode {
                ch56_l.copy_from_slice(l);
                ch56_r.copy_from_slice(r);
            } else {
                ch56_l.copy_from_slice(pb_l);
                ch56_r.copy_from_slice(pb_r);
                if mode == 1 {
                    l.copy_from_slice(dry);
                    r.copy_from_slice(dry);
                }
            }
            if mic {
                for i in 0..64 {
                    if routes.mix_to_usb_ch12 {
                        l[i] = (l[i] + mic_l[i]).clamp(-1., 1.);
                        r[i] = (r[i] + mic_r[i]).clamp(-1., 1.);
                    }
                    if routes.mix_to_usb_ch56 {
                        ch56_l[i] = (ch56_l[i] + mic_l[i]).clamp(-1., 1.);
                        ch56_r[i] = (ch56_r[i] + mic_r[i]).clamp(-1., 1.);
                    }
                }
            }
            let (d_l, d_r): (&[f32], &[f32]) = if mic && routes.replace_usb_ch34 {
                (mic_l, mic_r)
            } else {
                (dry, dry)
            };
            if loop_mode {
                usb1::uac2_push_loop_capture(&loop_bus.send, [d_l, d_r, ch56_l, ch56_r], REC_LEVEL);
            } else {
                usb1::uac2_push_capture(l, r, d_l, d_r, ch56_l, ch56_r, REC_LEVEL);
            }
        }
        PEAK.fetch_max((peak * 400.0).min(100.0) as u32, Relaxed);
        BLOCKS.fetch_add(1, Relaxed);
        let spent = crate::gp180_board::get(0xe0001004).wrapping_sub(start);
        LAST.store(spent, Relaxed);
        HIGH.fetch_max(spent, Relaxed);
        WINDOW_PEAK.fetch_max(spent, Relaxed);
        if spent > budget {
            LATE.fetch_add(1, Relaxed);
            CONSECUTIVE = CONSECUTIVE.saturating_add(1);
            if original && CONSECUTIVE >= 6 {
                // Never starve the panel on an over-budget combination. Do
                // not replace a loud amp with dry input. Mute this graph
                // until the user edits it or changes preset.
                engine::limit();
            } else if CONSECUTIVE >= 2 && state & (1 << 10) != 0 && costs[0] != 0 {
                gp180_fx::cut_snap();
                OVERLOAD.store(true, Relaxed);
                SETTINGS.fetch_and(!(1 << 10), Relaxed);
            }
        } else {
            CONSECUTIVE = 0;
        }
    }
}
