// SPDX-License-Identifier: GPL-3.0-only
extern crate std;

use super::*;
use crate::{
    EFFECT_ID_EMPTY,
    dsp::NativeInsert,
    midi::d5::SNAP,
    nam::{A2_LITE_WEIGHT_COUNT, NamA2LiteEngine},
};

fn exercise(test: fn(&mut FwNode)) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut node = FwNode::new_for_device(Device::Gp180);
            node.init_defaults_for_device(Device::Gp180);
            node.defer_nam_prewarm = true;
            for i in 0..BLOCK_COUNT {
                node.try_set_slot_effect_id(i, EFFECT_ID_EMPTY).unwrap();
            }
            node.dsp.set_sample_rate(48_000);
            test(&mut node);
        })
        .unwrap()
        .join()
        .unwrap();
}

// One residual path and a non-zero head exercise the real A2 Lite loader.
fn capture(scale: f32) -> [u8; OPNM_WIRE_LEN] {
    let mut model = NamA2LiteEngine::zeroed();
    let mut weights = [0.0; A2_LITE_WEIGHT_COUNT];
    weights[0] = scale;
    weights[3] = 0.75;
    weights[63] = 0.5;
    weights[1821] = 0.8;
    weights[1870] = 0.75;
    model
        .load_a2_lite_raw_weights(&weights, 48_000, 1., 1., None, None, None)
        .unwrap();
    let mut data = [0; OPNM_WIRE_LEN];
    model.encode_opnm(&mut data);
    data
}

fn assign(n: &mut FwNode, slot: usize, cat: usize) {
    n.try_set_slot_effect_id(slot, effect_id_for_model(cat, 0))
        .unwrap();
    n.try_set_slot_power(slot, true).unwrap();
}

fn play(n: &mut FwNode) -> [f32; 64] {
    let mut native_calls = 0;
    let mut heard = [0.; 64];
    for _ in 0..32 {
        let mut l = core::array::from_fn(|i| if i % 32 < 16 { 0.08 } else { -0.08 });
        let mut r = l;
        n.service_stereo_audio_block_with_insert(
            &mut l,
            &mut r,
            None,
            Some(NativeInsert {
                slot: SNAP as usize,
                process: &mut |_, _, _| native_calls += 1,
            }),
        );
        assert!(l.iter().chain(&r).all(|x| x.is_finite()));
        heard = l;
    }
    assert_eq!(native_calls, 32);
    heard
}

#[test]
fn live_nam_ir_replace_and_erase_preserve_native_insert_and_preset() {
    exercise(|n| {
        assign(n, SNAP as usize, 3);
        n.restore_nam_bank_slot(0, &[b'N'; 16], &capture(1.0));
        n.gp180_library_changed();
        assert!(!n.nam_diag().nam_loaded);
        assign(n, 4, 3);
        assign(n, 6, 6);
        n.set_slot_param(4, NAM_SLOT_PARAM_IDX, 15.);
        n.set_slot_param(6, CAB_IR_SLOT_PARAM_IDX, 10.);
        let raw = n.active_preset;
        n.restore_nam_bank_slot(14, &[b'A'; 16], &capture(0.25));
        n.restore_cab_bank_slot(9, &[b'I'; 16], &[32000, 16000]);
        n.gp180_library_changed();
        assert!(n.dsp.nam.prewarmed && n.dsp.is_ir_fft_ready());
        assert_eq!(n.loaded_cab_slot, Some(10));
        assert_eq!(n.loaded_nam_slot, Some(15));
        let diag = n.nam_diag();
        assert!(diag.nam_active && diag.weight_crc32 != 0);
        let a = play(n);
        assert!(n.nam_diag().nam_frames > diag.nam_frames);
        n.restore_nam_bank_slot(14, &[b'B'; 16], &capture(0.8));
        n.gp180_library_changed();
        assert_ne!(n.nam_diag().weight_crc32, diag.weight_crc32);
        let b = play(n);
        assert!(a.iter().zip(b).any(|(x, y)| (*x - y).abs() > 0.001));
        n.restore_cab_bank_slot(9, &[b'R'; 16], &[0, 0, 0, 0, 32000]);
        n.gp180_library_changed();
        let c = play(n);
        assert!(b.iter().zip(c).any(|(x, y)| (*x - y).abs() > 0.001));
        n.gp180_forget_asset(true, 14);
        n.gp180_forget_asset(false, 9);
        n.gp180_library_changed();
        assert!(!n.nam_diag().nam_loaded);
        assert_eq!(n.loaded_cab_slot, Some(0));
        assert!(!n.nam_slots_ref()[14].occupied && !n.cab_slots_ref()[9].occupied);
        assert_eq!(n.active_preset, raw);
        play(n);
    });
}

#[test]
fn scene_cache_and_deferred_cab_switch_keep_the_same_nam_weights() {
    exercise(|n| {
        assign(n, 4, 3);
        assign(n, 6, 6);
        n.restore_nam_bank_slot(0, &[b'A'; 16], &capture(0.2));
        n.restore_nam_bank_slot(1, &[b'B'; 16], &capture(0.8));
        n.restore_cab_bank_slot(2, &[b'I'; 16], &[32000, 16000]);
        n.set_slot_param(4, NAM_SLOT_PARAM_IDX, 1.);
        n.active_scenes = crate::PresetScenes::from_preset_bytes(&n.active_preset);
        n.active_scenes.scenes[1].set_param_override(4, NAM_SLOT_PARAM_IDX as u8, 2.0);
        n.active_scenes.scenes[2].set_param_override(4, NAM_SLOT_PARAM_IDX as u8, 2.0);
        n.active_scenes.scenes[2].set_param_override(6, CAB_IR_SLOT_PARAM_IDX as u8, 3.0);
        n.gp180_library_changed();
        let first = n.nam_diag().weight_crc32;
        n.select_scene(1);
        assert!(n.dsp.active_scene_nam_ptr.is_some());
        let second = n.nam_diag().weight_crc32;
        assert_ne!(first, second);
        n.select_scene(2);
        assert!(n.pending_scene_asset_sync);
        n.gp180_service_assets();
        assert_eq!(n.loaded_cab_slot, Some(3));
        assert_eq!(n.nam_diag().weight_crc32, second);
        n.select_scene(0);
        n.gp180_service_assets();
        assert_eq!(n.nam_diag().weight_crc32, first);
        assert_eq!(n.loaded_cab_slot, Some(0));
    });
}

#[test]
fn user_cab_knob_is_not_a_factory_ir_selector() {
    exercise(|n| {
        let id = crate::user_fx_effect_id(crate::USER_FX_CAT_CAB, 7);
        n.try_set_slot_effect_id(6, id).unwrap();
        n.set_slot_param(6, CAB_IR_SLOT_PARAM_IDX, 75.0);
        n.sync_dsp_from_active();
        n.gp180_library_changed();
        assert_eq!(n.dsp.slots[6].effect_id, id);
        assert_eq!(n.dsp.slots[6].params[CAB_IR_SLOT_PARAM_IDX], 75.0);
        assert_eq!(n.loaded_cab_slot, Some(0));
    });
}

#[test]
fn native_first_keeps_nam_b_and_stereo_cab_independent() {
    exercise(|n| {
        assign(n, SNAP as usize, 3);
        assign(n, 11, 3);
        assign(n, 6, 6);
        n.restore_nam_bank_slot(2, &[b'B'; 16], &capture(0.7));
        n.set_slot_param(11, NAM_SLOT_PARAM_IDX, 3.);
        n.cab_ir_bank_mut()[0][0] = 28000;
        n.cab_ir_bank_r_mut()[0][5] = 28000;
        n.commit_restored_cab_slot_in_place_stereo(
            0,
            &[b'S'; 16],
            &[0; SLOT_LONG_NAME_LEN],
            6,
            true,
        );
        n.set_slot_param(6, CAB_IR_SLOT_PARAM_IDX, 1.);
        n.gp180_library_changed();
        assert_eq!(n.loaded_nam_slot, None);
        assert_eq!(n.loaded_nam_b_slot, Some(3));
        assert!(n.dsp.nam_b_mut().prewarmed && n.dsp.cab_is_stereo_ir);
        let d = n.nam_diag();
        assert!(d.nam_active && d.nam_slot == 3 && d.weight_crc32 != 0);
        play(n);
        assert!(n.nam_diag().nam_frames > d.nam_frames);
        n.gp180_forget_asset(true, 2);
        n.gp180_forget_asset(false, 0);
        n.gp180_library_changed();
        assert!(!n.dsp.cab_is_stereo_ir && !n.nam_diag().nam_loaded);
        play(n);
    });
}
