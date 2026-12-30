// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 rotary encoders. Stock 1.1.1 at 0x5324, 0x5a42 and 0x18108.
//! The GP-180 routes all four encoders through XBARA1.
use crate::{
    clocks, controls_uart,
    gp180_board::{mask, put},
    hal::{IOMUXC_BASE, mmio_write16},
};
use opengp150_core::EncoderFilter;

// Mux offset, SION + ALT, input-select offset, daisy, pad value.
// The physical IN14/15 and IN16/17 pairs cross at XBARA1.
const INPUTS: [(usize, u32, usize, u32, u32); 8] = [
    (0x184, 0x11, 0x64c, 1, 0x1f0b0), // ENC1 A: GPIO_B1_02 -> IN16
    (0x188, 0x11, 0x62c, 3, 0x1f0b0), // ENC1 B: GPIO_B1_03 -> IN17
    (0x17c, 0x11, 0x644, 1, 0x1f0b0), // ENC2 A: GPIO_B1_00 -> IN14
    (0x180, 0x11, 0x648, 1, 0x1f0b0), // ENC2 B: GPIO_B1_01 -> IN15
    (0x1cc, 0x13, 0x624, 1, 0x1b0b0), // ENC3 A: GPIO_SD_B0_04 -> IN08
    (0x1d0, 0x13, 0x628, 1, 0x1b0b0), // ENC3 B: GPIO_SD_B0_05 -> IN09
    (0x1b4, 0x13, 0x60c, 1, 0x1b0b0), // ENC4 A: GPIO_B1_14 -> IN02
    (0x1b8, 0x13, 0x610, 1, 0x1b0b0), // ENC4 B: GPIO_B1_15 -> IN03
];

/// # Safety
/// GP-180 only. Call during pin setup with the IOMUXC and XBARA1 clocks
/// enabled, before polling the four quadrature decoders.
pub unsafe fn init() {
    unsafe {
        for (mux, mode, select, daisy, pad) in INPUTS {
            put(IOMUXC_BASE + mux + 0x1f0, pad);
            put(IOMUXC_BASE + mux, mode);
            put(IOMUXC_BASE + select, daisy);
        }
        mask(0x400a_c018, 0x3c30_0000, 0); // GPR6, XBAR bidirectional lines as inputs
        clocks::xbara1_init();
        controls_uart::init_encoders();
        // Stock GP-180 leaves FILT off on all four instances. Keep the
        // shared four-count software filter for each individual knob.
        for base in [0x403c_8000, 0x403c_c000, 0x403d_0000, 0x403d_4000] {
            mmio_write16(base + 2, 0);
        }
    }
}

/// Returns detents in PARA, quick knob 1, 2, 3 order.
///
/// # Safety
/// Requires init() and exclusive ownership of the encoder position latches.
#[inline(never)] // Keep one polling entry point for the offline ARM trace.
pub unsafe fn read(filters: &mut [EncoderFilter; 4]) -> [i8; 4] {
    unsafe { controls_uart::read_encoder_deltas(filters) }
}
