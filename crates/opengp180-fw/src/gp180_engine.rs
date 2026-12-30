// SPDX-License-Identifier: GPL-3.0-only
//! One original OpenGP engine shared by the GP-180 panel and SAI ISR.
//! The UI copies its small view under the guard, then paints after release.
use crate::usb1;
use core::{
    ptr::addr_of_mut,
    sync::atomic::{
        AtomicBool, AtomicU8, AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};
use opengp150_core::{
    Device, USB_MODE_FX_LOOP,
    dsp::{NativeInsert, TUNER_DEC4_LEN},
    fw_node::FwNode,
    looper::{LOOPER_MAX_SAMPLES, LooperState},
    runtime::{PitchWindow, TUNER_INTERVAL_MS, UsbLoopOutput},
};

#[unsafe(link_section = ".ocram_bss")]
static mut NODE: FwNode = FwNode::new();
#[unsafe(link_section = ".sdram_bss")]
static mut LISTS: opengp150_core::SetlistBank = opengp150_core::SetlistBank::empty();
#[unsafe(link_section = ".sdram_bss")]
static mut LOOP: [i16; LOOPER_MAX_SAMPLES] = [0; LOOPER_MAX_SAMPLES];
#[unsafe(link_section = ".sdram_bss")]
static mut UNDO: [i16; LOOPER_MAX_SAMPLES / 4] = [0; LOOPER_MAX_SAMPLES / 4];
#[unsafe(link_section = ".sdram_bss")]
static mut TUNER: [f32; TUNER_DEC4_LEN] = [0.; TUNER_DEC4_LEN];

static READY: AtomicBool = AtomicBool::new(false);
static CPU_LIMIT: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicBool = AtomicBool::new(false);
static AUX: AtomicBool = AtomicBool::new(false);
static TRRS: AtomicBool = AtomicBool::new(false);
static USB_MODE: AtomicU8 = AtomicU8::new(0);
static LOOP_STATUS: AtomicU8 = AtomicU8::new(0);
static LAST_TUNER: AtomicU32 = AtomicU32::new(0);
static MISSES: AtomicU8 = AtomicU8::new(0);
static BUSY_BLOCKS: AtomicU32 = AtomicU32::new(0);

// No pointer outlives the closure. An interrupt preempting a long patch
// change must not spin waiting for the preempted foreground thread.
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        BUSY.store(false, Release);
    }
}

fn acquire() -> Option<Guard> {
    BUSY.compare_exchange(false, true, Acquire, Relaxed)
        .ok()
        .map(|_| Guard)
}

/// Foreground only. Keep any blocking IO and all rendering outside this closure.
pub fn with<R>(action: impl FnOnce(&mut FwNode) -> R) -> R {
    locked(|n| {
        let result = action(n);
        n.gp180_service_assets();
        result
    })
}

fn locked<R>(action: impl FnOnce(&mut FwNode) -> R) -> R {
    let _guard = acquire().expect("nested GP-180 node borrow");
    let n = unsafe { &mut *addr_of_mut!(NODE) };
    let result = action(n);
    TRRS.store(n.global.hp_mode == 1, Relaxed);
    USB_MODE.store(n.global.usb_mode, Relaxed);
    AUX.store(
        n.tuner.enabled
            || !matches!(n.looper.state, LooperState::Empty | LooperState::Stopped)
            || n.looper.pending_rec_sync
            || n.looper.pending_play_sync
            || n.global.usb_mode == USB_MODE_FX_LOOP
            || n.global.eq_enabled
            || n.global.main_out_mode != 0
            || n.global.input_level_db != 0
            || n.global.no_cab_left
            || n.global.no_cab_right,
        Relaxed,
    );
    result
}

/// Foreground only for short bounded snapshots and idle panel/tuner polling.
/// Leave USB live. A half-transfer arriving in this window stays pending
/// until release instead of fading one block to silence on each collision.
pub fn brief<R>(action: impl FnOnce(&mut FwNode) -> R) -> R {
    const ENABLE: *mut u32 = 0xe000_e100 as *mut u32;
    const DISABLE: *mut u32 = 0xe000_e180 as *mut u32;
    const SAI_IRQ: u32 = 1 << 10;
    unsafe {
        let restore = ENABLE.read_volatile() & SAI_IRQ;
        DISABLE.write_volatile(SAI_IRQ);
        core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
        let (result, pending) = locked(|n| {
            let result = action(n);
            (result, n.pending_scene_asset_sync)
        });
        ENABLE.write_volatile(restore);
        // Setlist song changes may queue a NAM or cab switch. Resolve
        // that work only after restoring the SAI interrupt.
        if pending {
            locked(FwNode::gp180_service_assets);
        }
        result
    }
}

pub fn trrs() -> bool {
    TRRS.load(Relaxed)
}
pub fn loop_status() -> u8 {
    LOOP_STATUS.load(Relaxed)
}
pub fn usb_mode() -> u8 {
    USB_MODE.load(Relaxed)
}
pub fn needs_original() -> bool {
    AUX.load(Relaxed)
}
pub fn set_original(on: bool) {
    ORIGINAL.store(on, Release);
    CPU_LIMIT.store(false, Release);
}
pub fn limit() {
    CPU_LIMIT.store(true, Release);
}
pub fn limited() -> bool {
    CPU_LIMIT.load(Acquire)
}
pub fn original() -> bool {
    ORIGINAL.load(Acquire) || needs_original()
}
pub fn busy_blocks() -> u32 {
    BUSY_BLOCKS.load(Relaxed)
}

/// # Safety
/// Called once after initialising and zeroing all BSS regions, before enabling DMA.
#[inline(never)]
pub unsafe fn init() {
    with(|n| unsafe {
        n.init_defaults_for_device(Device::Gp180);
        n.attach_setlist_bank(&mut *addr_of_mut!(LISTS));
        n.hw_deferred_bulk_flash = true;
        n.defer_nam_prewarm = true;
        n.dsp.skip_output_vol_in_dsp = true;
        n.dsp.set_sample_rate(48000);
        // Match the GP-150's lower 32 MiB configuration. Do not infer upper
        // RAM availability solely from the SEMC window programmed by ROM.
        n.attach_looper_buffers(
            &mut *addr_of_mut!(LOOP),
            None,
            Some(&mut *addr_of_mut!(UNDO)),
            None,
        );
    });
    READY.store(true, Release);
}

/// Pitch detection is expensive. Copy only the decimated history while the
/// ISR cannot touch the node, then release the guard for the NSDF search.
#[inline(never)]
pub fn poll(ms: u32) {
    if ms.wrapping_sub(LAST_TUNER.load(Relaxed)) < TUNER_INTERVAL_MS {
        return;
    }
    LAST_TUNER.store(ms, Relaxed);
    let dec = unsafe { &mut *addr_of_mut!(TUNER) };
    let Some(window) = brief(|n| {
        n.tuner
            .enabled
            .then(|| PitchWindow::capture(&n.dsp, &n.tuner, dec))
    }) else {
        MISSES.store(0, Relaxed);
        return;
    };
    let pitch = window.detect(dec);
    let mut misses = MISSES.load(Relaxed);
    brief(|n| n.tuner.publish_pitch(&mut misses, pitch));
    MISSES.store(misses, Relaxed);
}

/// Only the SAI ISR may call this. It never blocks or steals a node under edit.
pub fn audio<R>(action: impl FnOnce(&mut FwNode) -> R) -> Option<R> {
    if !READY.load(Acquire) {
        return None;
    }
    let Some(_guard) = acquire() else {
        BUSY_BLOCKS.fetch_add(1, Relaxed);
        return None;
    };
    Some(action(unsafe { &mut *addr_of_mut!(NODE) }))
}

pub struct LoopBus {
    active: bool,
    output: UsbLoopOutput,
    pub send: [[f32; 64]; 2],
}
impl LoopBus {
    pub const fn new() -> Self {
        Self {
            active: false,
            output: UsbLoopOutput::new(),
            send: [[0.; 64]; 2],
        }
    }
    pub fn sync(&mut self, active: bool) {
        if self.active != active {
            usb1::uac2_reset_loop_queues();
            self.active = active;
            self.output.reset_stream();
        }
        if active {
            self.send.fill([0.; 64]);
        }
    }
    #[inline(never)]
    pub fn process(
        &mut self,
        n: &mut FwNode,
        l: &mut [f32; 64],
        r: &mut [f32; 64],
        ret: Option<&[[f32; 64]; 2]>,
        native: NativeInsert<'_>,
    ) {
        if self.active {
            let stream = usb1::loop_stream(&mut self.send, ret);
            self.output.process(stream, l, r, |l, r, insert| {
                n.service_stereo_audio_block_with_insert(l, r, Some(insert), Some(native));
            });
        } else {
            n.service_stereo_audio_block_with_insert(l, r, None, Some(native));
            self.output.idle(l, r);
        }
        LOOP_STATUS.store(self.output.status(), Relaxed);
    }
}
