// SPDX-License-Identifier: GPL-3.0-only
//! The GP-180's native SnapTone runs in place in the original 12-slot chain.
#![cfg(feature = "gp180-board")]

use opengp150_core::{
    CAT_USB_FX_LOOP, Device, default_effect_id_for_category,
    dsp::{NativeInsert, UsbFxLoopBlock},
    effect_id_for_model,
    fw_node::FwNode,
};

const NATIVE: usize = 10;
const USB: usize = 8;

fn with_node(test: fn(&mut FwNode)) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut n = FwNode::new();
            n.init_defaults_for_device(Device::Gp180);
            n.dsp.skip_output_vol_in_dsp = true;
            for slot in &mut n.dsp.slots {
                slot.enabled = false;
            }
            n.dsp.slots[NATIVE].effect_id = effect_id_for_model(3, 0);
            n.dsp.slots[NATIVE].enabled = true;
            test(&mut n)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn native_moves_before_and_after_usb_return() {
    with_node(|n| {
        n.dsp.slots[USB].effect_id = default_effect_id_for_category(CAT_USB_FX_LOOP);
        n.dsp.slots[USB].enabled = true;
        for native_first in [false, true] {
            if native_first {
                n.dsp.order.swap(NATIVE, USB);
            }
            let mut seen = Vec::new();
            let mut send = [[0.; 64]; 2];
            let ret = [[0.125; 64], [-0.125; 64]];
            let mut loop_io = UsbFxLoopBlock::new(&mut send, Some(&ret));
            let (mut l, mut r) = ([0.25; 64], [-0.25; 64]);
            let mut model = |l: &mut [f32], r: &mut [f32], route: u8| {
                seen.push((l[0], r[0], route));
                l.fill(0.5);
                r.fill(-0.5);
            };
            n.service_stereo_audio_block_with_insert(
                &mut l,
                &mut r,
                Some(&mut loop_io),
                Some(NativeInsert {
                    slot: NATIVE,
                    process: &mut model,
                }),
            );
            assert!(loop_io.visited());
            if native_first {
                assert_eq!(seen, [(0.25, -0.25, 0)]);
                assert_eq!(send, [[0.5; 64], [-0.5; 64]]);
                assert_eq!([l, r], ret);
            } else {
                assert_eq!(seen, [(0.125, -0.125, 0)]);
                assert_eq!(send, [[0.25; 64], [-0.25; 64]]);
                assert_eq!([l, r], [[0.5; 64], [-0.5; 64]]);
            }
        }
    });
}

#[test]
fn native_obeys_right_route_bypass_disable_and_tuner_mute() {
    with_node(|n| {
        n.dsp.routes[NATIVE] = 2;
        for phase in 0..5 {
            n.dsp.slots[NATIVE].enabled = phase != 1;
            n.dsp.global_bypass = phase == 2;
            n.tuner.enabled = phase == 3;
            n.tuner.mode = 2;
            if phase == 4 {
                n.dsp.slots[NATIVE].effect_id = effect_id_for_model(5, 0);
            }
            let (mut l, mut r) = ([0.25; 64], [0.25; 64]);
            let mut calls = 0;
            n.service_stereo_audio_block_with_insert(
                &mut l,
                &mut r,
                None,
                Some(NativeInsert {
                    slot: NATIVE,
                    process: &mut |_, r, route| {
                        assert_eq!(route, 2);
                        calls += 1;
                        r.fill(0.5);
                    },
                }),
            );
            assert_eq!(calls, usize::from(phase == 0));
            match phase {
                0 => assert_eq!([l, r], [[0.25; 64], [0.5; 64]]),
                1 | 2 => assert_eq!([l, r], [[0.25; 64]; 2]),
                3 => assert_eq!([l, r], [[0.; 64]; 2]),
                _ => (),
            }
        }
    });
}

#[test]
fn model_identity_survives_reset_and_legacy_migration() {
    use opengp150_core::{
        NAM_BANK, NAM_SLOT_PARAM_IDX, PRESET_SCHEMA_OFFSET, migrate_legacy_preset_bytes,
        preset_param_offset,
    };
    with_node(|n| {
        n.seed_opening_preset = true;
        n.perform_factory_reset(1);
        assert_eq!(n.device(), Device::Gp180);
        assert_eq!(&n.active_preset[12..14], &0x1800u16.to_le_bytes());
        assert_eq!(&n.active_preset[0x2c..0x3b], b"OpenGP180 Clean");
        assert_eq!(&n.bank_presets_ref()[2][0x2c..0x3a], b"OpenGP180 Bank");

        // GP-150 migration would rewrite a reference to its last NAM bank slot.
        let reference = (NAM_BANK + 27) as f32;
        let offset = preset_param_offset(3, NAM_SLOT_PARAM_IDX);
        n.set_slot_param(3, NAM_SLOT_PARAM_IDX, reference);
        n.active_preset[PRESET_SCHEMA_OFFSET..PRESET_SCHEMA_OFFSET + 2].fill(0);
        let before = n.active_preset;
        assert!(!migrate_legacy_preset_bytes(&mut n.active_preset));
        assert_eq!(n.active_preset, before);
        n.sync_dsp_from_active();
        assert_eq!(
            &n.active_preset[offset..offset + 4],
            &reference.to_le_bytes()
        );
        assert_eq!(n.dsp.slots[3].params[NAM_SLOT_PARAM_IDX], reference);
        assert!(!n.dsp.nam.loaded);

        n.seed_opening_preset = false;
        n.init_defaults_for_device(Device::Gp150);
        assert_eq!(&n.active_preset[12..14], &0x1500u16.to_le_bytes());
        assert_eq!(&n.active_preset[0x2c..0x3b], b"OpenGP150 Clean");
        n.set_slot_param(3, NAM_SLOT_PARAM_IDX, reference);
        assert_eq!(n.dsp.slots[3].params[NAM_SLOT_PARAM_IDX], NAM_BANK as f32);
    });
}

#[test]
fn invalid_front_panel_edits_preserve_the_working_preset() {
    use opengp150_core::{BLOCK_COUNT, fw_node::ChainEditError::*};
    with_node(|n| {
        let usb = default_effect_id_for_category(CAT_USB_FX_LOOP);
        n.try_set_slot_effect_id(USB, usb).unwrap();
        let saved = n.active_preset;
        assert_eq!(n.try_set_slot_effect_id(9, usb), Err(DuplicateUsbLoop));
        assert_eq!(n.try_set_slot_power(BLOCK_COUNT, true), Err(InvalidSlot));
        let nam = effect_id_for_model(3, 0);
        assert!(!n.can_set_slot_effect(9, nam));
        assert_eq!(n.try_set_slot_effect_id(9, nam), Err(NamLimit));
        n.set_slot_effect_id(9, nam);
        assert_eq!(n.active_preset, saved);
    });
}

#[test]
fn gp180_rejects_gp150_commands_before_any_state_or_update_change() {
    use opengp150_core::{
        BLOCK_COUNT, CMD_CUSTOM_BULK_XFER, CMD_CUSTOM_FACTORY_RESET, CMD_DEVICE_INFO,
        CMD_FW_UPDATE_START, CMD_PRESET_SAVE, CMD_SUITE_FW_HEAD, CMD_UPLOAD_NAM,
        fw_node::FwSysExReceiver,
    };
    with_node(|node| {
        let saved = node.active_preset;
        let body = [1u8; 64];
        for cmd in [
            CMD_DEVICE_INFO,
            CMD_CUSTOM_FACTORY_RESET,
            CMD_PRESET_SAVE,
            CMD_CUSTOM_BULK_XFER,
            CMD_SUITE_FW_HEAD,
            CMD_FW_UPDATE_START,
            CMD_UPLOAD_NAM,
        ] {
            node.handle_command(0, cmd, &body, 1, |_| {});
        }
        assert!(!node.apply_import_record_body(CMD_UPLOAD_NAM, &body));
        assert_eq!(saved, node.active_preset);
        assert_eq!(node.fw_status.state, 0);
        assert!(node.dirty_factory_reset.is_none());
        assert!(node.dirty_save_slot.is_none());
        assert_eq!(node.dirty_nam_mask, 0);
        assert_eq!(node.dsp.slots.len(), BLOCK_COUNT);
        let mut rx = FwSysExReceiver::new();
        for msg in [[0xf0, 0x7f, 0, 0, 0, 0xf7], [0xf0, 0, 0, 0, 0, 0xf7]] {
            assert!(
                rx.process_sysex(node, &msg, |_| panic!("unexpected response"))
                    .is_err()
            );
        }
    });
}
