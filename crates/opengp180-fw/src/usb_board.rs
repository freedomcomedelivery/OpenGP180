// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 USB identity and bootloader handoff. The endpoints and class
//! implementations are shared with the upstream GP-150 USB driver.
use super::*;

const VID: [u8; 2] = crate::BOARD.profile().usb_vid.to_le_bytes();
const PID: [u8; 2] = crate::BOARD.profile().usb_pid.to_le_bytes();
const REVISION: [u8; 2] = [7, 4];
pub(super) static DEVICE_DESCRIPTOR: [u8; 18] = [
    0x12,
    0x01,
    0x00,
    0x02,
    0xEF,
    0x02,
    0x01,
    0x40,
    VID[0],
    VID[1],
    PID[0],
    PID[1],
    REVISION[0],
    REVISION[1],
    0x01,
    0x02,
    0x03,
    0x01,
];
pub(super) static STR_2_PROD: [u8; 26] = utf16_desc(b"OpenGP180 E1");
pub(super) static STR_4_CFG: [u8; 34] = utf16_desc(b"OpenGP180 Config");
pub(super) static STR_5_AUD: [u8; 32] = utf16_desc(b"OpenGP180 Audio");
pub(super) static STR_6_MIDI: [u8; 30] = utf16_desc(b"OpenGP180 MIDI");

/// Detect the cable from VBUS, independently of USB suspend and SET_CONFIGURATION.
/// Only the GP-180 main loop owns the cable state. Audio runs during PHY reset.
pub struct Cable {
    present: bool,
    changed: Option<u32>,
}

impl Cable {
    fn vbus() -> bool {
        // USB_ANALOG VBUS_DETECT_STAT.VBUS_VALID, not the port's suspend bit.
        unsafe { mmio_read32(0x400d81c0) & 8 != 0 }
    }

    pub fn new() -> Self {
        Self {
            present: Self::vbus(),
            changed: None,
        }
    }

    pub unsafe fn poll(&mut self, ms: u32) {
        let present = Self::vbus();
        if present == self.present {
            self.changed = None;
            return;
        }
        if ms.wrapping_sub(*self.changed.get_or_insert(ms)) < 30 {
            return;
        }
        self.changed = None;
        self.present = present;
        // Suppress only USB until init re-enables it. The DMA ISR observes
        // inactive streams before any endpoint descriptors are reset.
        with_usb_irq_masked(|| unsafe {
            mmio_write32(0xe000e18c, 1 << 17); // ICER3 IRQ113
            mmio_write32(0xe000e28c, 1 << 17); // ICPR3 IRQ113
            if mmio_read32(0x400fc080) & 3 != 0 {
                detach_bus();
            }
            EP1_IN_ALT.store(0, Ordering::Release);
            EP1_OUT_ALT.store(0, Ordering::Release);
            EP0_PENDING_OUT_LEN.store(0, Ordering::Release);
            PENDING_ADDR.store(0, Ordering::Release);
            MIDI_TX_HEAD.store(0, Ordering::Release);
            MIDI_TX_TAIL.store(0, Ordering::Release);
            MIDI_RX_HEAD.store(0, Ordering::Release);
            MIDI_RX_TAIL.store(0, Ordering::Release);
            uac2_reset_loop_queues();
        });
        if present {
            unsafe { init() };
        }
    }
}

pub(super) unsafe fn enable_phy() -> bool {
    unsafe {
        UAC2_SAMPLE_RATE.store(48_000, Ordering::Relaxed);
        // Unlike the GP-150 startup, GP-180 leaves CPU/SEMC and DCDC alone.
        // PLL3 may still be bypassed on cold boot. Keep a locked 480 MHz
        // root untouched and bound the wait when enabling a stopped PLL.
        const PLL3: usize = 0x400d8010;
        let pll = mmio_read32(PLL3);
        if pll & ((1 << 13) | 2) != (1 << 13) {
            mmio_modify32(PLL3, |v| (v & !0xc000) | (1 << 16));
        }
        mmio_modify32(PLL3, |v| (v & !2) | 0x3040);
        if !spin_wait_mask32(PLL3, 1 << 31, true, 200_000) {
            return false;
        }
        mmio_modify32(PLL3, |v| v & !(1 << 16));
        mmio_modify32(0x400fc080, |v| v | 3);
        dsb();
        true
    }
}
