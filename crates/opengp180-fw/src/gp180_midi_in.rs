// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 jack 1 selects EXP or TRS MIDI IN. Jack 2 has a separate FS mux.
//! Stock v1.1.1 ITCM offsets 0xa904, 0xcfa4, 0xcfb4 and 0x2a1c8 establish
//! the selector polarities and FS inputs. LPUART1 setup is shared with GP-150.

use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

#[cfg(target_os = "none")]
use crate::{
    controls_uart::{LPUART1_BASE as UART, init_midi_uart},
    gp180_board::{get, gpio, level, mask, put},
    hal::dsb,
    iomuxc::GPIO2_BASE as GPIO2,
};

pub struct Stats {
    pub enabled: bool,
    pub bytes: u32,
    pub errors: u32,
    pub dropped: u32,
}

// A producer in IRQ20 and one reader in the foreground. Capacity 255 bytes
// covers 81 ms at 31,250 baud. Keep parsing and preset work out of the IRQ.
struct Receiver {
    queue: [AtomicU8; 256],
    head: AtomicU8,
    tail: AtomicU8,
    resync: AtomicBool,
    bytes: AtomicU32,
    errors: AtomicU32,
    dropped: AtomicU32,
}

impl Receiver {
    const fn new() -> Self {
        Self {
            queue: [const { AtomicU8::new(0) }; 256],
            head: AtomicU8::new(0),
            tail: AtomicU8::new(0),
            resync: AtomicBool::new(false),
            bytes: AtomicU32::new(0),
            errors: AtomicU32::new(0),
            dropped: AtomicU32::new(0),
        }
    }

    // Only called with the hardware receiver and its interrupt source off.
    fn clear(&self) {
        self.tail.store(self.head.load(Acquire), Release);
        self.resync.store(true, Relaxed);
    }

    #[inline(always)]
    fn error(&self) {
        self.errors.fetch_add(1, Relaxed);
        self.resync.store(true, Relaxed);
    }

    #[inline(always)]
    fn receive(&self, byte: u8) {
        self.bytes.fetch_add(1, Relaxed);
        let head = self.head.load(Relaxed);
        let next = head.wrapping_add(1);
        if next == self.tail.load(Acquire) {
            self.dropped.fetch_add(1, Relaxed);
            self.resync.store(true, Relaxed);
            return;
        }
        // Lost data must not turn the second half of a CC into a new CC.
        // Real-time bytes pass through without restoring running status.
        if self.resync.load(Relaxed) && byte < 0xf8 {
            if byte < 0x80 || byte == 0xf7 {
                self.dropped.fetch_add(1, Relaxed);
                return;
            }
            self.resync.store(false, Relaxed);
        }
        self.queue[head as usize].store(byte, Relaxed);
        self.head.store(next, Release);
    }

    fn pop(&self) -> Option<u8> {
        let tail = self.tail.load(Relaxed);
        if tail == self.head.load(Acquire) {
            return None;
        }
        let byte = self.queue[tail as usize].load(Relaxed);
        self.tail.store(tail.wrapping_add(1), Release);
        Some(byte)
    }
}

static RX: Receiver = Receiver::new();
static READY: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static FS_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn stats() -> Stats {
    Stats {
        enabled: ENABLED.load(Relaxed),
        bytes: RX.bytes.load(Relaxed),
        errors: RX.errors.load(Relaxed),
        dropped: RX.dropped.load(Relaxed),
    }
}

pub fn pop() -> Option<u8> {
    RX.pop()
}

const ERROR_FLAGS: u32 = 0xf << 16; // OR, NF, FE, PF
const RDRF: u32 = 1 << 21;

#[cfg(target_os = "none")]
#[unsafe(link_section = ".text.itcm_irq")]
pub unsafe extern "C" fn irq() {
    unsafe {
        loop {
            let status = get(UART + 0x14);
            if status & ERROR_FLAGS != 0 {
                // On a line error, drop the suspect FIFO contents and wait
                // for a fresh MIDI status. Clearing OR lets RX start again.
                RX.error();
                put(UART + 0x14, status & ERROR_FLAGS);
                put(UART + 0x28, 0x4088); // RXFLUSH, RXFE, TXFE
                break;
            }
            if status & RDRF == 0 {
                break;
            }
            RX.receive(get(UART + 0x1c) as u8);
        }
        dsb();
    }
}

/// Call after board pin and USB PLL setup, before enabling interrupts.
#[cfg(target_os = "none")]
pub unsafe fn init() {
    unsafe {
        // GP-180 v1.1.1 0x5324..0x5a42. Start in EXP mode pending the
        // saved settings. AD_B0_13 is LPUART1_RX ALT2 + SION, no daisy.
        gpio(GPIO2, 22, 0x194, 0x1b0b0, Some(false));
        put(0x401f_82e0, 0x1b0b0);
        put(0x401f_80f0, 0x12);
        mask(0x400f_c07c, 0, 3 << 24); // CCGR5.CG12
        dsb();
        let ok = init_midi_uart();
        put(UART + 0x18, 0); // RX gated below, leave TX and jack 2 alone
        dsb();
        READY.store(ok, Relaxed);
    }
}

/// Foreground only. Call with true for MIDI IN and false for EXP.
#[cfg(target_os = "none")]
pub fn set_enabled(enabled: bool) {
    if ENABLED.load(Relaxed) == enabled || !READY.load(Relaxed) {
        return;
    }
    unsafe {
        put(UART + 0x18, 0);
        dsb();
        level(GPIO2, 22, enabled);
        put(UART + 0x28, 0x4088);
        put(UART + 0x14, ERROR_FLAGS | (1 << 20)); // W1C including IDLE
        put(0xe000_e280, 1 << 20); // clear any pending IRQ20
        dsb();
        RX.clear();
        if enabled {
            put(UART + 0x18, (1 << 18) | (1 << 21) | (1 << 27)); // RE, RIE, ORIE
        }
        ENABLED.store(enabled, Relaxed);
    }
}

/// GPIO1[24] and GPIO1[26] are already debounced and active-high in Events.
pub const fn fs_mask(mode: u8) -> u32 {
    match mode {
        1 => 1 << 24,
        2 => 3 << 24,
        _ => 0,
    }
}

/// GPIO2[4] is initialized low by gp180_board::pins(). No MIDI TX here.
#[cfg(target_os = "none")]
pub fn set_fs_mode(mode: u8) {
    let fs = fs_mask(mode) != 0;
    if FS_ENABLED.load(Relaxed) != fs {
        unsafe { level(GPIO2, 4, fs) };
        FS_ENABLED.store(fs, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jack2_selects_only_the_stock_fs_inputs() {
        assert_eq!(fs_mask(0), 0);
        assert_eq!(fs_mask(1), 1 << 24);
        assert_eq!(fs_mask(2), (1 << 24) | (1 << 25));
        assert_eq!(fs_mask(3), 0);
    }

    #[test]
    fn midi_stream_wraps_without_losing_running_status_or_clock() {
        let rx = Receiver::new();
        rx.clear();
        let packet = [0xb1, 48, 0xf8, 127, 48, 0, 0xc1, 2, 1, 0xf0, 1, 0xf7];
        for _ in 0..100 {
            for byte in packet {
                rx.receive(byte);
            }
            for byte in packet {
                assert_eq!(rx.pop(), Some(byte));
            }
            assert_eq!(rx.pop(), None);
        }
        assert_eq!(rx.bytes.load(Relaxed), 1200);
        assert_eq!(rx.dropped.load(Relaxed), 0);
    }

    #[test]
    fn overflow_line_error_and_mode_change_resync_on_new_status() {
        let rx = Receiver::new();
        for _ in 0..255 {
            rx.receive(0xf8);
        }
        rx.receive(0xb0);
        for _ in 0..255 {
            assert_eq!(rx.pop(), Some(0xf8));
        }
        for byte in [48, 0xf8, 127, 0xc0, 1] {
            rx.receive(byte);
        }
        assert_eq!(rx.pop(), Some(0xf8));
        assert_eq!(rx.pop(), Some(0xc0));
        assert_eq!(rx.pop(), Some(1));
        assert_eq!(rx.dropped.load(Relaxed), 3);
        rx.error();
        rx.receive(2);
        assert_eq!(rx.pop(), None);
        rx.receive(0xb0);
        rx.receive(48);
        rx.clear();
        rx.receive(127);
        assert_eq!(rx.pop(), None);
        assert_eq!(rx.errors.load(Relaxed), 1);
        assert_eq!(rx.dropped.load(Relaxed), 5);
    }
}
