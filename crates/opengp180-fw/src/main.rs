// SPDX-License-Identifier: GPL-3.0-only
//! OpenGP180. Board startup, pin mapping, audio glue and storage are local.
//! Drivers with the same peripherals are compiled from the upstream sources.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![cfg_attr(test, allow(dead_code))]

#[cfg(target_os = "none")]
use opengp150_core::performance::player as gp180_play;
#[cfg(target_os = "none")]
use opengp150_core::performance::{bank as gp180_bank, remote as gp180_midi, ui as gp180_ui};

#[cfg(target_os = "none")]
const BOARD: opengp150_core::Device = opengp150_core::Device::Gp180;
#[cfg(target_os = "none")]
#[used]
#[unsafe(link_section = ".rodata.itcm.device")]
static DEVICE_MARKER: [u8; 24] = BOARD.elf_marker();

#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/clocks.rs"]
mod clocks;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/controls_uart.rs"]
mod controls_uart;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/edma.rs"]
mod edma;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/hal.rs"]
mod hal;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/iomuxc.rs"]
mod iomuxc;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/sai_codec.rs"]
mod sai_codec;
#[cfg(target_os = "none")]
#[allow(dead_code)]
#[path = "../../opengp150-fw/src/usb1.rs"]
mod usb1;

#[cfg(target_os = "none")]
mod gp180_audio;

#[cfg(target_os = "none")]
mod gp180_board;
#[cfg(target_os = "none")]
mod gp180_bt;
#[cfg(any(test, target_os = "none"))]
mod gp180_drums;
#[cfg(target_os = "none")]
mod gp180_enc;
#[cfg(target_os = "none")]
mod gp180_engine;
#[cfg(any(test, target_os = "none"))]
mod gp180_fx;
#[cfg(any(test, target_os = "none"))]
mod gp180_input;
#[cfg(any(test, target_os = "none"))]
mod gp180_battery;
#[cfg(any(test, target_os = "none"))]
mod gp180_lcd;
#[cfg(target_os = "none")]
mod gp180_lcd_dma;
#[cfg(any(test, target_os = "none"))]
mod gp180_midi_in;
#[cfg(any(test, target_os = "none"))]
mod gp180_power;

#[cfg(any(test, target_os = "none"))]
mod gp180_phones;

#[cfg(target_os = "none")]
mod gp180_profile;
#[cfg(target_os = "none")]
mod gp180_rig;
#[cfg(target_os = "none")]
mod gp180_store;

#[cfg(any(test, target_os = "none"))]
mod shift;

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("Firmware target: thumbv7em-none-eabihf. Use cargo test for host checks.");
    std::process::exit(2);
}
