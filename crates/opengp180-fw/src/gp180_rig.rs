// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 bindings for the controller. Only the foreground owns this memory.
use crate::{gp180_engine as engine, gp180_lcd, gp180_store as store, usb1};
use opengp150_core::{
    fw_node::FwNode,
    performance::{
        player::Player,
        rig::{self, Platform},
        ui::Telemetry,
    },
};

pub struct Hardware;
pub type Rig = rig::Rig<Hardware>;
const _: () = assert!(store::DETAIL_SIZE == rig::DETAIL_SIZE);
static INITIAL: Rig = Rig::EMPTY;
#[unsafe(link_section = ".sdram_bss")]
static mut VALIDATOR: opengp150_core::nam::NamA2LiteEngine =
    opengp150_core::nam::NamA2LiteEngine::zeroed();
#[unsafe(link_section = ".sdram_bss")]
static mut USER_FX: opengp150_core::user_fx::UserFxBank =
    opengp150_core::user_fx::UserFxBank::zeroed();
#[unsafe(link_section = ".sdram_bss")]
static mut RIG: core::mem::MaybeUninit<Rig> = core::mem::MaybeUninit::uninit();

/// # Safety
/// Called once after SDRAM init, before starting the audio interrupt.
pub unsafe fn init(p: &mut Player, extra: &[u8]) -> &'static mut Rig {
    unsafe {
        let ptr = (&raw mut RIG).cast::<Rig>();
        core::ptr::copy_nonoverlapping(&raw const INITIAL, ptr, 1);
        let rig = &mut *ptr;
        engine::with(|n| {
            n.dsp.attach_user_fx_bank(&mut *(&raw mut USER_FX));
            n.user_fx_cache_flush = Some(crate::hal::flush_code_region);
        });
        rig.boot(p, extra);
        rig
    }
}

impl Platform for Hardware {
    const PRESET_ID: u16 = crate::BOARD.profile().preset_id;
    fn with<R>(f: impl FnOnce(&mut FwNode) -> R) -> R {
        engine::with(f)
    }
    fn brief<R>(f: impl FnOnce(&mut FwNode) -> R) -> R {
        engine::brief(f)
    }
    fn set_original(enabled: bool) {
        engine::set_original(enabled)
    }
    fn original() -> bool {
        engine::original()
    }
    fn busy_blocks() -> u32 {
        engine::busy_blocks()
    }
    fn limited() -> bool {
        engine::limited()
    }
    fn telemetry() -> Telemetry {
        Telemetry {
            usb_configured: usb1::is_configured(),
            usb_loop_status: engine::loop_status(),
            usb_loop_diag: usb1::uac2_loop_diag(),
            cpu_pct: (crate::gp180_audio::timing()[0]
                / (crate::clocks::current_display_budget_cycles() / 100).max(1))
            .min(100) as u8,
        }
    }
    fn brightness(percent: u8) {
        gp180_lcd::brightness(percent)
    }
    fn valid_nam(data: &[u8]) -> bool {
        // Same upstream parser as the DSP. Never disturb a playing model on failed upload.
        unsafe {
            (&mut *(&raw mut VALIDATOR))
                .decode_opnm_deferred(data)
                .is_ok()
        }
    }
    fn read_asset(key: usize, copy: u8, offset: usize, dst: &mut [u8]) -> bool {
        unsafe { store::read_asset(key, copy, offset, dst) }
    }
    fn write_asset(key: usize, copy: u8, header: &[u8; 128], data: &[u8]) -> bool {
        unsafe { store::write_asset(key, copy, header, data) }
    }
    fn read_detail(id: u8, data: &mut [u8; rig::DETAIL_SIZE]) -> bool {
        unsafe { store::read_detail(id, data) }
    }
    fn write_detail(id: u8, data: &[u8; rig::DETAIL_SIZE]) -> bool {
        unsafe { store::write_detail(id, data) }
    }
    fn commit(root: &[u8], generation: Option<u32>) -> bool {
        unsafe {
            match generation {
                Some(expected) => store::save_bank(root, expected),
                None => store::save(root),
            }
        }
    }
}
