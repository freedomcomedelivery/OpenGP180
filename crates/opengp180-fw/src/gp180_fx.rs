// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 storage and DWT timing for the D5 signal path.
//! DMA10 is the sole owner after startup initializes DTCM and SDRAM.
#![cfg(target_os = "none")]

use opengp150_core::performance::{
    legacy::{Chain, History, Meter},
    player::COUNT,
};

#[unsafe(link_section = ".sdram_bss")]
static mut HISTORY: History = History::EMPTY;
static mut STATE: Chain = Chain::EMPTY;
static mut COSTS: [u32; 3] = [0; 3];

const _: () = assert!(core::mem::size_of::<History>() <= 400 * 1024);
const _: () = assert!(core::mem::size_of::<Chain>() <= 4096);

/// # Safety
/// Call only from the non-reentrant audio ISR between frames.
pub unsafe fn reset_costs() {
    unsafe { COSTS = [0; 3] }
}

/// # Safety
/// Call only from the non-reentrant audio ISR between frames.
pub unsafe fn costs() -> [u32; 3] {
    unsafe { COSTS }
}

/// # Safety
/// Call only from the non-reentrant audio ISR between frames.
pub unsafe fn cut_snap() {
    unsafe { (&mut *(&raw mut STATE)).cut_snap() }
}

#[inline(always)]
fn tick() -> u32 {
    unsafe { crate::gp180_board::get(0xe0001004) }
}

/// # Safety
/// Call only from the non-reentrant audio ISR after memory initialization.
/// The callback must not re-enter the adapter or access the timing totals.
#[inline(always)]
pub unsafe fn process_ordered(
    l: f32,
    r: f32,
    enabled: u16,
    params: &[u8; COUNT],
    bypass: bool,
    order: &[u8; COUNT],
    local: &[[u8; COUNT]; 2],
    snap: impl FnMut(f32) -> f32,
) -> (f32, f32) {
    unsafe {
        let state = &mut *(&raw mut STATE);
        let history = &mut *(&raw mut HISTORY);
        let totals = &mut *(&raw mut COSTS);
        state.process_ordered(
            history,
            [l, r],
            enabled,
            params,
            bypass,
            order,
            local,
            snap,
            Meter {
                ticks: tick,
                totals,
            },
        )
    }
}
