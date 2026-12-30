// SPDX-License-Identifier: GPL-3.0-only
use super::{
    std::{thread, vec::Vec},
    suite::Outcome,
    *,
};
use crate::midi::{MidiCcParamMap, MidiDiagSnapshot, MidiLearnState, StompAssign, StompTargetKind};

fn large(f: fn()) {
    thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn exchange(r: &mut Rig<Board>, p: &mut Player, cmd: u32, body: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    assert!(matches!(
        r.suite(p, true, 3, cmd, body, |bytes| data.extend_from_slice(bytes)),
        Outcome::Packet
    ));
    data
}

fn global(
    r: &mut Rig<Board>,
    p: &mut Player,
    apply: impl FnOnce(&mut GlobalSettings),
) -> GlobalSettings {
    let mut g = Board::with(|n| n.global);
    apply(&mut g);
    let mut req = [0; 1 + GlobalSettings::WIRE_LEN];
    req[0] = 1;
    g.encode((&mut req[1..]).try_into().unwrap());
    GlobalSettings::decode(&exchange(r, p, og::CMD_CUSTOM_GLOBAL, &req)).unwrap()
}

fn usb(r: &mut Rig<Board>, p: &mut Player, bytes: &[u8]) {
    let mut editor = Editor::new();
    for &byte in bytes {
        assert!(!editor.byte(byte, r, p, true, |_| panic!()));
    }
}

#[test]
fn custom_routes_midi_learn_and_realtime_use_three_decoders() {
    large(|| {
        let (mut r, mut p) = boot();
        let gain = Board::with(|n| n.global.input_level_db);
        let g = global(&mut r, &mut p, |g| {
            g.midi_in_source = 3;
            g.midi_channel = 2;
            g.midi_clock_sync = true;
            g.midi_tx_feedback = true;
            g.midi_cc_profile = 1;
            g.input_level_db = gain.wrapping_add(1);
        });
        assert_eq!(g.input_level_db, gain);
        // A learned mapping carries its own channel and is independent of
        // the channel used for Program Changes.
        exchange(
            &mut r,
            &mut p,
            og::CMD_CUSTOM_MIDI_CC_MAP,
            &[3, 2, 11, MidiCcParamMap::SLOT_GLOBAL_VOL, 0],
        );
        for b in [0xb4, 101, 54] {
            r.ble_byte(&mut p, b, 100)
        }
        let data = exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_CC_MAP, &[0]);
        assert!(matches!(
            MidiLearnState::decode(&data[..8]),
            Some(MidiLearnState::Captured {
                ch: 5,
                num: 101,
                ..
            })
        ));
        let mapping = MidiCcParamMap::decode(&data[8 + 11 * MidiCcParamMap::WIRE_LEN..]).unwrap();
        assert!(mapping.enabled);
        assert_eq!(mapping.midi_ch, 5);
        usb(&mut r, &mut p, &[0xb4, 101, 127]);
        assert_eq!(Board::with(|n| n.global.output_vol), 100);
        for b in [0xb4, 101, 0xf8, 0] {
            r.trs_byte(&mut p, b, 200)
        }
        assert_eq!(Board::with(|n| n.global.output_vol), 0);
        usb(&mut r, &mut p, &[0xb2, 101, 127]);
        assert_eq!(Board::with(|n| n.global.output_vol), 0);
        exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_CC_MAP, &[3, 1, 2]);
        for b in [0x91, 42, 103] {
            r.trs_byte(&mut p, b, 205)
        }
        // Learning changes the trigger while keeping the factory C action.
        let before = Board::with(|n| n.dsp.slots[8].enabled);
        for b in [0x91, 42, 115] {
            r.ble_byte(&mut p, b, 210)
        }
        assert_eq!(Board::with(|n| n.last_tap_ms), 210);
        assert_eq!(Board::with(|n| n.dsp.slots[8].enabled), before);
        for i in 1..=26 {
            r.trs_byte(&mut p, 0xf8, 200 + i * 20)
        }
        assert_eq!(p.bpm, 125);
        r.trs_byte(&mut p, 0xfa, 730);
        assert!(p.drum);
        r.trs_byte(&mut p, 0xfc, 740);
        assert!(!p.drum);
        let bytes = exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_DIAG, &[0]);
        let d = MidiDiagSnapshot::decode(&bytes).unwrap();
        assert!(d.clock_locked && d.usb_midi_rx > 0 && d.ble_midi_rx > 0 && d.trs_midi_rx > 0);
        global(&mut r, &mut p, |g| g.midi_in_source = 1);
        for b in [0xb4, 101, 127, 0xfa] {
            r.trs_byte(&mut p, b, 755)
        }
        assert_eq!(Board::with(|n| n.global.output_vol), 0);
        assert!(!p.drum);
        usb(&mut r, &mut p, &[0xc0, 98, 0xc1, 99, 127]);
        assert_eq!(index(&p), 0);
        usb(&mut r, &mut p, &[0xc1, 98, 0]);
        assert_eq!(index(&p), 0);
        let mut tx = Vec::new();
        p.drain_feedback(|msg| tx.extend_from_slice(msg));
        assert_eq!(tx, [0xc1, 98, 0xc1, 0]);
    });
}

#[test]
fn stomp_c_and_external_assignments_survive_save_and_recall() {
    large(|| {
        let (mut r, mut p) = boot();
        let mut cm = Board::with(|n| n.ctrl_map);
        cm.ctrl[0].mode = 4; // DRUM
        cm.exp[2].min_val = 12;
        let mut buf = [0; 1 + PresetControlMap::WIRE_LEN];
        buf[0] = 1;
        cm.encode((&mut buf[1..]).try_into().unwrap());
        assert_eq!(
            exchange(&mut r, &mut p, og::CMD_CUSTOM_CTRL_MAP, &buf),
            buf[1..]
        );
        let mut st = StompAssign::zeroed();
        st.enabled = true;
        st.behavior = 1;
        st.trigger_num = 102;
        st.led_color = 5;
        st.targets[0].kind = StompTargetKind::BlockBypass as u8;
        st.targets[0].slot = 8;
        let mut req = [0; 2 + StompAssign::WIRE_LEN];
        req[..2].copy_from_slice(&[1, 2]);
        st.encode(&mut req[2..]);
        exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_STOMP, &req);
        exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_STOMP, &[3, 1]);
        let c = 1 << 19;
        r.control(
            &mut p,
            Events {
                down: c,
                rising: c,
                ..Default::default()
            },
            [0; 4],
            20,
        );
        assert!(Board::with(|n| n.dsp.slots[8].enabled));
        r.control(
            &mut p,
            Events {
                down: c,
                ..Default::default()
            },
            [0; 4],
            24,
        );
        assert_eq!(p.stomp_leds.unwrap()[2], 5);
        r.control(
            &mut p,
            Events {
                falling: c,
                ..Default::default()
            },
            [0; 4],
            40,
        );
        assert!(!Board::with(|n| n.dsp.slots[8].enabled));
        let before = p.drum;
        r.control(
            &mut p,
            Events {
                rising: 1 << 24,
                ..Default::default()
            },
            [0; 4],
            45,
        );
        assert_ne!(p.drum, before);
        let mut save = [0; 24];
        save[4] = 99;
        save[8..13].copy_from_slice(b"CHECK");
        assert!(matches!(
            r.suite(&mut p, true, 0, og::CMD_PRESET_SAVE, &save, |_| panic!()),
            Outcome::Ack
        ));
        let (mut r, mut p) = boot();
        p.recall(32, 2);
        r.refresh(&mut p);
        assert_eq!(Board::with(|n| n.midi_cfg.stomps[2]), st);
        assert_eq!(Board::with(|n| n.ctrl_map), cm);
        usb(&mut r, &mut p, &[0xb0, 102, 127]);
        assert!(Board::with(|n| n.dsp.slots[8].enabled));
        usb(&mut r, &mut p, &[0xb0, 102, 0]);
        assert!(!Board::with(|n| n.dsp.slots[8].enabled));
        p.recall(0, 0);
        r.refresh(&mut p);
        assert_eq!(Board::with(|n| n.midi_cfg), ui::default_midi());
        assert_ne!(Board::with(|n| n.ctrl_map), cm);
        req[1] = 12;
        assert!(matches!(
            r.suite(
                &mut p,
                true,
                3,
                og::CMD_CUSTOM_MIDI_STOMP,
                &req,
                |_| panic!()
            ),
            Outcome::Reject
        ));
        assert_eq!(Board::with(|n| n.midi_cfg), ui::default_midi());
    });
}

#[test]
fn d5_defaults_keep_master_bypass_and_pc_but_explicit_maps_win() {
    large(|| {
        let (mut r, mut p) = boot();
        usb(&mut r, &mut p, &[0xb0, 7, 0, 64, 127, 20, 80]);
        assert_eq!(p.volume, 0);
        assert!(p.bypass);
        assert_eq!(p.patch().params[0], og::midi::cc_percent(80));
        let delay = Board::with(|n| {
            n.midi_cfg.stomps[2].targets[0].kind = StompTargetKind::BlockBypass as u8;
            n.dsp.slots[8].enabled
        });
        usb(&mut r, &mut p, &[0xb0, 20, 100]);
        assert_eq!(p.patch().params[0], og::midi::cc_percent(100));
        assert_eq!(Board::with(|n| n.dsp.slots[8].enabled), delay);
        usb(&mut r, &mut p, &[0xb0, 0, 32, 0xc0, 2, 0, 99, 127]);
        assert_eq!(index(&p), 96);
        let before = p.patch().params[0];
        let map = MidiCcParamMap {
            enabled: true,
            cc_num: 20,
            block_slot: MidiCcParamMap::SLOT_GLOBAL_INPUT,
            ..Default::default()
        };
        let mut req = [0; 2 + MidiCcParamMap::WIRE_LEN];
        req[0] = 1;
        map.encode(&mut req[2..]);
        exchange(&mut r, &mut p, og::CMD_CUSTOM_MIDI_CC_MAP, &req);
        usb(&mut r, &mut p, &[0xb0, 20, 127]);
        assert_eq!(Board::with(|n| n.global.input_level_db), 20);
        assert_eq!(p.patch().params[0], before);
    });
}

#[test]
fn compact_bank_import_preserves_full_graph_scenes_and_c_assignments() {
    large(|| {
        let (mut r, mut p) = boot();
        Board::with(|n| {
            n.ctrl_map.ctrl[2].target_slot = 5;
            n.midi_cfg.stomps[2].trigger_num = 91;
            n.active_scenes.scenes[2].set_param_override(8, 0, 23.);
        });
        assert!(r.save(&mut p, 0));
        let full = r.saved[0];
        let before = *p.bank_data(0);
        let mut new = before;
        new[0].output = 22;
        let record = p.bank_record(0, &new);
        assert!(r.import(0, &record, 0, &before, &new, 1));
        p.replace(0, 0, new);
        r.refresh(&mut p);
        let (reopened, loaded) = boot();
        assert_eq!(loaded.patch().output, 22);
        let actual = &reopened.saved[0];
        assert_eq!(actual.preset.raw, full.preset.raw);
        assert_eq!(actual.preset.scenes, full.preset.scenes);
        assert_eq!(actual.ctrl, full.ctrl);
        assert_eq!(actual.midi, full.midi);
        assert_eq!(actual.midi.stomps[2].trigger_num, 91);
    });
}
