// SPDX-License-Identifier: GPL-3.0-only
//! Opt-in two-boot acceptance test of the actual desktop app actions over USB.
//! Run muted with a factory 33C. Use a new, empty directory for each run.
use super::*;
use crate::{
    link::Link,
    ogp_bundle::{OgpBundle, OgpSharePayload},
};

fn compare(app: &mut OpenGp150App, expected: &OgpSharePayload) {
    let link = app.link.as_mut().unwrap();
    let current = link.read_preset(None).unwrap();
    assert_eq!(current.slot, 99);
    assert_eq!(current.raw, expected.preset);
    assert_eq!(link.get_scenes().unwrap(), expected.scenes);
}

fn transfer(app: &mut OpenGp150App, payload: &OgpSharePayload) {
    assert!(app.apply_ogp_payload(payload), "{}", app.status_msg);
    assert_eq!(app.target_slot, 99);
    compare(app, payload);
    app.save_current_preset(None);
    assert!(!app.preset_dirty, "{}", app.status_msg);
    assert!(app.status_msg.contains("P099"), "{}", app.status_msg);
    compare(app, payload);
    println!(
        "PASS .ogp import, save ACK and byte-exact readback of P099 {}",
        app.preset.name
    );
}

#[test]
#[ignore = "Real GP-180 only. Temporarily overwrites 33C. Run stage, cold boot, then restore."]
fn gp180_suite_usb() {
    let phase = std::env::var("GP180_SUITE_PHASE").unwrap();
    assert!(matches!(
        phase.as_str(),
        "read" | "stage" | "restore" | "recover"
    ));
    let dir = PathBuf::from(std::env::var_os("GP180_SUITE_DIR").unwrap());
    let mut app = OpenGp150App::default();
    let target = TargetLink::Hardware(Link::connect(Some("OpenGP180")).unwrap());
    assert_eq!(target.session_mode(), Some(1));
    app.activate_link(target);
    assert!(app.gp180_connected() && !app.demo_mode);
    let info = app.custom_info.as_ref().unwrap();
    assert!(info.banner.starts_with(b"OpenGP180-FW"));
    assert!(app.custom_telemetry.is_some());
    assert_eq!(app.preset.device_id, 0x1800);
    println!(
        "PASS Suite USB session, firmware {:?} build {}, telemetry, P{:03} {}, Auto Save {}",
        info.git_hash_opt(),
        info.build_id,
        app.preset.slot,
        app.preset.name,
        app.global.auto_save_preset
    );
    let link = app.link.as_mut().unwrap();
    let mut names = Vec::new();
    for start in (1..=99).step_by(16) {
        names.extend(link.read_preset_names_batch(start, 16).unwrap());
    }
    assert_eq!(names.len(), 99);
    for (index, (slot, name)) in names.iter().enumerate() {
        assert_eq!(*slot as usize, index + 1);
        assert!(!name.is_empty());
    }
    println!(
        "PASS names for all 99 slots, P001 {}, P099 {}",
        names[0].1, names[98].1
    );
    if phase == "read" {
        let slot = app.preset.slot;
        let other = if slot == 1 { 99 } else { 1 };
        assert!(link.gp180_snapshot(other).is_err());
        let expected = link.get_scenes().unwrap();
        app.scenes.scenes[2].set_param_override(8, 0, 67.);
        let exported = app.ogp_payload().unwrap();
        assert_eq!(exported.scenes, expected);
        assert_eq!(exported.preset, app.preset.raw);
        assert!(app.refresh_ogp_share_code());
        assert_eq!(
            OgpSharePayload::decode_share_code(&app.ogp_share_code_buf)
                .unwrap()
                .scenes,
            expected
        );
        println!("PASS stale slot rejected and fresh .ogp and OGP1 export despite stale UI scenes");
        if std::env::var_os("GP180_SLOW_METER_TEST").is_some() {
            let ctx = egui::Context::default();
            app.preset_name_scan_next = None;
            for count in [1, 0] {
                app.last_sync_at = std::time::Instant::now() - std::time::Duration::from_secs(1);
                app.poll_live_hardware_sync(&ctx);
                assert!(app.gp180_connected() && !app.demo_mode);
                assert_eq!(app.consecutive_link_errors, count);
            }
            println!("PASS delayed meter reply, next poll recovers without disconnect");
        }
        return;
    }
    assert_eq!(app.global, link.get_global().unwrap());
    let original = dir.join("33C-original.ogp");
    let changed = dir.join("33C-check.ogp");
    let load = |path: &PathBuf| {
        OgpBundle::from_json(&fs::read_to_string(path).unwrap())
            .unwrap()
            .payload
    };
    let save = |path: &PathBuf, v| fs::write(path, OgpBundle::from_payload(v).to_json()).unwrap();
    if phase == "stage" {
        assert_eq!(app.preset.slot, 1);
        assert!(!original.exists() && !changed.exists());
        let mut source = app.ogp_payload().unwrap();
        assert_eq!(source.preset, app.preset.raw);
        assert_eq!(app.preset.name, "Punky");
        app.load_preset_slot(99);
        assert_eq!(app.preset.slot, 99);
        assert_eq!(app.preset.name, "OpenGP150 Bank");
        assert_eq!(app.preset.raw, app.ogp_preset_bytes());
        save(&original, app.ogp_payload().unwrap());
        compare(&mut app, &load(&original));
        source.preset[4..6].copy_from_slice(&99u16.to_le_bytes());
        source.preset[0x2c..0x3c].fill(0);
        source.preset[0x2c..0x34].copy_from_slice(b"Suite 33");
        source.scenes.scenes[2].set_param_override(8, 0, 23.);
        save(&changed, source);
        app.send_fx_power(8, true);
        app.send_fx_param(8, 0, 37.);
        let link = app.link.as_mut().unwrap();
        let read = link.read_preset(None).unwrap();
        assert!(read.modules[8].enabled);
        assert_eq!(read.modules[8].params[0], 37.);
        let mut order = read.order;
        order.swap(1, 2);
        link.set_chain_order(&order).unwrap();
        let mut routes = read.routes;
        routes[8] = 1;
        assert_eq!(link.set_slot_routes(&routes).unwrap(), routes);
        let read = link.read_preset(None).unwrap();
        assert_eq!((read.order, read.routes), (order, routes));
        println!("PASS live FX power, parameter, routing, order");
        transfer(&mut app, &load(&changed));
    } else {
        app.load_preset_slot(99);
        assert_eq!(app.preset.slot, 99);
        if phase == "restore" {
            compare(&mut app, &load(&changed));
            println!("PASS cold boot retained all 1128 preset bytes and all scenes");
        }
        transfer(&mut app, &load(&original));
    }
    app.load_preset_slot(1);
    assert_eq!((app.preset.slot, app.preset.name.as_str()), (1, "Punky"));
    println!("PASS returned to 1A Punky");
}

/// Opt-in exercise of the R4 UI methods. Use a dedicated directory so the
/// saved P099 and S8 never get replaced by an interrupted second activation.
#[test]
#[ignore = "Real GP-180 R4. Temporarily replaces 33C and S8. Stage, cold boot, restore."]
fn gp180_r4_suite_usb() {
    use opengp150_core::{SETLIST_COUNT, SETLIST_MAX_SONGS, Setlist, SongEntry};
    let phase = std::env::var("GP180_SUITE_PHASE").unwrap();
    assert!(matches!(
        phase.as_str(),
        "read" | "stage" | "restore" | "recover"
    ));
    let dir = PathBuf::from(std::env::var_os("GP180_SUITE_DIR").unwrap());
    let mut app = OpenGp150App::default();
    let target = TargetLink::Hardware(Link::connect(Some("OpenGP180")).unwrap());
    app.activate_link(target);
    assert!(app.gp180_r4() && !app.demo_mode, "{}", app.status_msg);
    let info = app.custom_info.as_ref().unwrap();
    println!(
        "PASS GP-180 R4 USB session, firmware {:?}, build {}, P{:03} {}, S{} song {}, Auto Save {}",
        info.git_hash_opt(),
        info.build_id,
        app.preset.slot,
        app.preset.name,
        app.global.active_setlist_idx + 1,
        app.global.active_song_idx + 1,
        app.global.auto_save_preset
    );
    let mut lists = [Setlist::empty(); SETLIST_COUNT];
    for (i, list) in lists.iter_mut().enumerate() {
        app.load_setlist(i).unwrap();
        *list = app.setlist_bank.lists[i];
        println!("S{} {} songs={}", i + 1, list.name_str(), list.song_count);
    }
    let current = app.ogp_payload().unwrap();
    assert_eq!(current.ctrl_map, app.ctrl_map);
    assert_eq!(current.midi_cfg, app.midi_cfg);
    if std::env::var_os("GP180_SUITE_EXPORT").is_some() {
        fs::write(dir.join(format!("P{:03}.ogp", app.preset.slot)), OgpBundle::from_payload(current.clone()).to_json()).unwrap();
    }
    let code = current.encode_share_code();
    assert_eq!(OgpSharePayload::decode_share_code(&code).unwrap(), current);
    let _ = app.link.as_mut().unwrap().get_midi_diag().unwrap();
    println!(
        "PASS all eight setlists, active Ctrl/EXP, 12 stomps, 12 CC maps, MIDI diagnostics and OGP1"
    );
    if phase == "read" {
        return;
    }

    let original = dir.join("33C-original.ogp");
    let changed = dir.join("33C-check.ogp");
    let backup = dir.join("lists-original.bin");
    let load = |path: &PathBuf| {
        OgpBundle::from_json(&fs::read_to_string(path).unwrap())
            .unwrap()
            .payload
    };
    const S8: usize = SETLIST_COUNT - 1;
    let mut test_list = Setlist::empty();
    test_list.set_name("R4 Suite");
    test_list.song_count = SETLIST_MAX_SONGS as u8;
    for (i, song) in test_list.songs.iter_mut().enumerate() {
        *song = SongEntry::from_parts(
            &format!("Song {:02}", i + 1),
            i as u8 + 1,
            (i % 4) as u8,
            900 + i as u16,
        );
    }
    test_list.songs[31] = SongEntry::from_parts("Last song", 99, 2, 1370);
    if phase == "stage" {
        assert_eq!(app.preset.slot, 1);
        assert!(!original.exists() && !changed.exists() && !backup.exists());
        assert!(
            lists[S8].songs[lists[S8].song_count as usize..]
                .iter()
                .all(|s| *s == SongEntry::empty())
        );
        let mut data = Vec::new();
        for l in &lists {
            let mut raw = [0u8; Setlist::FLASH_RECORD_LEN];
            l.encode_flash_record(&mut raw);
            data.extend_from_slice(&raw);
        }
        fs::write(&backup, data).unwrap();
        app.load_preset_slot(99);
        assert_eq!(app.preset.slot, 99);
        let mut patch = app.ogp_payload().unwrap();
        fs::write(&original, OgpBundle::from_payload(patch.clone()).to_json()).unwrap();
        assert_eq!(load(&original), patch);
        patch.preset[0x2c..0x3c].fill(0);
        patch.preset[0x2c..0x34].copy_from_slice(b"R4 Suite");
        patch.scenes.scenes[2].set_param_override(8, 0, 23.);
        patch.ctrl_map.exp[2].min_val = 19;
        patch.ctrl_map.exp[2].max_val = 82;
        patch.ctrl_map.ctrl[2].target_slot = 4;
        patch.ctrl_map.quick_knobs = [4, 5, 8];
        patch.midi_cfg.stomps[2].trigger_kind = 1;
        patch.midi_cfg.stomps[2].trigger_num = 91;
        patch.midi_cfg.stomps[2].enabled = true;
        patch.midi_cfg.stomps[2].targets[0] = StompTarget {
            kind: StompTargetKind::BlockBypass as u8,
            slot: 8,
            param: 0,
            invert: false,
        };
        patch.midi_cfg.cc_maps[11] = MidiCcParamMap {
            enabled: true,
            cc_num: 92,
            block_slot: 8,
            param_idx: 0,
            min_pct: 21,
            max_pct: 78,
            ..MidiCcParamMap::zeroed()
        };
        fs::write(&changed, OgpBundle::from_payload(patch.clone()).to_json()).unwrap();
        let patch = load(&changed);
        app.setlist_bank.lists[S8] = test_list;
        app.save_setlist_edits(S8).unwrap();
        assert_eq!(
            app.link.as_mut().unwrap().get_setlist(S8 as u8).unwrap(),
            test_list
        );
        println!("PASS S8 wrote and read all 32 songs including P099, scene 3 and 137 BPM");
        let (li, si) = (
            app.global.active_setlist_idx as usize,
            app.global.active_song_idx as usize,
        );
        if li != S8 && si < lists[li].song_count as usize && lists[li].songs[si].preset_idx == 1 {
            app.jump_setlist_song(S8, 31).unwrap();
            assert_eq!(
                (app.preset.slot, app.scenes.active_scene, app.drum.bpm),
                (99, 2, 137)
            );
            app.jump_setlist_song(li, si).unwrap();
            assert_eq!(app.preset.slot, 1);
            app.load_preset_slot(99);
            assert_eq!(app.preset.slot, 99);
            println!("PASS Jump S8 song 32 => P099 S3 137 BPM, returned to previous song");
        }
        let link = app.link.as_mut().unwrap();
        assert_eq!(link.set_ctrl_map(&patch.ctrl_map).unwrap(), patch.ctrl_map);
        assert_eq!(
            link.set_stomp_slot(2, &patch.midi_cfg.stomps[2]).unwrap().1[2],
            patch.midi_cfg.stomps[2]
        );
        assert_eq!(
            link.set_cc_map(11, &patch.midi_cfg.cc_maps[11]).unwrap().1[11],
            patch.midi_cfg.cc_maps[11]
        );
        assert!(matches!(
            link.arm_midi_learn_stomp(2).unwrap().0,
            MidiLearnState::ArmedStomp { slot: 2 }
        ));
        assert!(matches!(
            link.cancel_midi_learn().unwrap().0,
            MidiLearnState::Idle
        ));
        println!("PASS Ctrl/EXP, FS C stomp, CC map and arm/cancel MIDI Learn");
        // A raw controller event is optional for test endpoints that tunnel only SysEx.
        if std::env::var_os("GP180_LEARN_USB").is_some() {
            assert!(matches!(
                link.arm_midi_learn_param(10, 8, 0).unwrap().0,
                MidiLearnState::ArmedParam { .. }
            ));
            link.send_raw_midi(&[0xb0, 93, 64]).unwrap();
            let (learn, maps) = link.get_cc_maps().unwrap();
            assert!(
                matches!(learn, MidiLearnState::Captured { .. }),
                "{learn:?}"
            );
            assert!(maps[10].enabled && maps[10].cc_num == 93 && maps[10].block_slot == 8);
            link.cancel_midi_learn().unwrap();
            let mut values = Vec::new();
            for value in [0, 127] {
                link.send_raw_midi(&[0xb0, 93, value]).unwrap();
                let base = link.read_preset(None).unwrap();
                assert_eq!(base.slot, 99);
                values.push(base.modules[8].params[0]);
            }
            assert!(values[0] < values[1], "{values:?}");
            println!("PASS USB CC93 captured by Learn, slot 8 parameter 0 moved {values:?}");
        }
        transfer(&mut app, &patch);
        assert_eq!(app.ogp_payload().unwrap(), patch);
        println!("PASS .ogp R4 full export after SAVE including 84 control and 392 MIDI bytes");
    } else {
        let data = fs::read(&backup).unwrap();
        assert_eq!(data.len(), SETLIST_COUNT * Setlist::FLASH_RECORD_LEN);
        let before: Vec<_> = data
            .chunks_exact(Setlist::FLASH_RECORD_LEN)
            .map(|chunk| Setlist::decode_flash_record(chunk).unwrap())
            .collect();
        let original = load(&original);
        app.load_preset_slot(99);
        assert_eq!(app.preset.slot, 99);
        if phase == "restore" {
            assert_eq!(lists[..S8], before[..S8]);
            assert_eq!(lists[S8], test_list);
            assert_eq!(app.ogp_payload().unwrap(), load(&changed));
            println!(
                "PASS cold boot: all 2184 preset, scene, control and MIDI bytes, all 32 songs, S1..S7 unchanged"
            );
        }
        transfer(&mut app, &original);
        assert_eq!(app.ogp_payload().unwrap(), original);
        app.setlist_bank.lists[S8] = before[S8];
        app.save_setlist_edits(S8).unwrap();
        app.load_setlist(S8).unwrap();
        assert_eq!(app.setlist_bank.lists[S8], before[S8]);
        println!("PASS restored 33C and S8, verified readback");
    }
    app.load_preset_slot(1);
    assert_eq!(app.preset.slot, 1);
    println!("PASS returned to 1A {}", app.preset.name);
}

const NAM_NAME: &str = "R5 Clean Tube Test";
const IR_NAME: &str = "R5 Short IR Test";
const FX_NAME: &str = "R5 Stereo Tremolo";

// The only plugin run in this test is the project's own reference implementation.
// Build from source rather than trusting any .ogfx supplied in the work directory.
fn r5_plugin(dir: &std::path::Path) -> Vec<u8> {
    use crate::user_fx_pack::{PackFxOptions, pack_elf_to_ogfx, parse_param_spec};
    use std::process::Command;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let obj = dir.join("tremolo.o");
    let elf = dir.join("tremolo.elf");
    let rust = Command::new("rustc").args(["--print", "target-libdir"]).output().unwrap();
    assert!(rust.status.success());
    let lld = PathBuf::from(String::from_utf8(rust.stdout).unwrap().trim())
        .parent().unwrap().join("bin/rust-lld");
    assert!(Command::new("clang")
        .args(["--target=thumbv7em-none-eabihf", "-mcpu=cortex-m7", "-mfpu=fpv5-d16",
            "-mfloat-abi=hard", "-O2", "-fPIC", "-ffreestanding", "-fno-common",
            "-fno-jump-tables", "-I"])
        .arg(root.join("sdk")).arg("-c").arg(root.join("examples/custom_fx/stereo_tremolo_mod.c"))
        .arg("-o").arg(&obj).status().unwrap().success());
    assert!(Command::new(lld)
        .args(["-flavor", "gnu", "-T"]).arg(root.join("sdk/opengp150_fx.ld"))
        .args(["--no-dynamic-linker", "-static", "-o"]).arg(&elf).arg(&obj)
        .status().unwrap().success());
    let params = ["Rate:0:100:42", "Depth:0:100:65", "Stereo:0:100:75",
        "Shape:0:100:35", "Level:0:100:50"].map(|s| parse_param_spec(s).unwrap()).to_vec();
    let package = pack_elf_to_ogfx(&fs::read(elf).unwrap(), &PackFxOptions {
        name: FX_NAME.into(), author: "OpenGP150".into(),
        category: opengp150_core::USER_FX_CAT_MOD, state_bytes: 4, stereo: true, params
    }).unwrap();
    opengp150_core::UserFxHeader::validate_package(&package).unwrap();
    fs::write(dir.join("tremolo.ogfx"), &package).unwrap();
    package
}

fn r5_models() -> (Vec<u8>, Vec<u8>) {
    use opengp150_core::nam::{NamA2LiteEngine, OPNM_WIRE_LEN};
    let mut amp = NamA2LiteEngine::zeroed();
    amp.load_clean_tube_default();
    let mut opnm = [0; OPNM_WIRE_LEN];
    amp.encode_opnm(&mut opnm);
    let (nam, _) = prepare_nam_a2_lite(&opnm).unwrap();

    // 128 samples of mono 48 kHz PCM with three impulses, through the actual WAV importer.
    let mut wav = b"RIFF".to_vec();
    wav.extend(292_u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend([1, 0, 1, 0]);
    wav.extend(48000_u32.to_le_bytes());
    wav.extend(96000_u32.to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(256_u32.to_le_bytes());
    wav.resize(300, 0);
    wav[44..46].copy_from_slice(&18000_i16.to_le_bytes());
    wav[62..64].copy_from_slice(&(-3400_i16).to_le_bytes());
    wav[86..88].copy_from_slice(&2200_i16.to_le_bytes());
    let ir = prepare_ir_wav(&wav, 48000).unwrap();
    assert_eq!(ir.len(), 8192);
    (nam, ir)
}

#[test]
#[ignore = "SDK build only (no MIDI). Requires clang, rust-lld and GP180_SUITE_DIR."]
fn gp180_r5_sdk_fixture() {
    let dir = PathBuf::from(std::env::var_os("GP180_SUITE_DIR").unwrap());
    let (nam, ir) = r5_models();
    let fx = r5_plugin(&dir);
    println!("PASS Suite NAM {} B, IR {} B, SDK tremolo {} B", nam.len(), ir.len(), fx.len());
}

fn r5_abort_partial(link: &mut TargetLink, slot: u8, nam: &[u8]) {
    use opengp150_core::{BULK_OP_ABORT, BULK_OP_CHUNK, BULK_OP_START, BulkState,
        BulkStatus, BulkTarget, CMD_CUSTOM_BULK_XFER, crc32_ieee};
    let data = crate::model::create_import_record(LibraryKind::Nam, slot.into(), NAM_NAME, nam).unwrap();
    let mut send = |req: &[u8]| {
        let pkt = link.command(3, CMD_CUSTOM_BULK_XFER, req, true).unwrap().unwrap();
        BulkStatus::decode(&pkt.body).unwrap()
    };
    let mut start = vec![BULK_OP_START, BulkTarget::Nam as u8, slot, 0];
    start.extend((data.len() as u32).to_le_bytes());
    start.extend(crc32_ieee(&data).to_le_bytes());
    assert_eq!(send(&start).state, BulkState::Receiving);
    let mut first = vec![BULK_OP_CHUNK, 1, 0, 0, 0, 0];
    first.extend(&data[..96]);
    let status = send(&first);
    send(&[BULK_OP_ABORT]);
    assert_eq!(status.confirmed_offset, 96);
    assert!(!link.read_library_slots(LibraryKind::Nam).unwrap()[slot as usize].occupied);
    println!("PASS cancellation after first ACK, slot still empty");
}

fn r5_layout(sid: u8) -> CustomLcdLayout {
    let mut layout = CustomLcdLayout::factory_template_for_screen(1 + sid, sid);
    layout.flags = opengp150_core::CUSTOM_LCD_FLAG_ENABLED;
    layout.custom_banner = *b"R5 Suite USB    ";
    layout.btn_map.swap(0, 1);
    layout.sanitize();
    layout
}

fn r5_patch(app: &mut OpenGp150App, [nam, cab, fx]: [u8; 3]) -> OgpSharePayload {
    use opengp150_core::{CAB_IR_SLOT_PARAM_IDX, NAM_SLOT_PARAM_IDX, USER_FX_CAT_MOD, effect_id_for_model};
    assert_eq!(app.preset.slot, 99);
    let link = app.link.as_mut().unwrap();
    assert!(!link.get_global().unwrap().auto_save_preset);
    // Keep the native SnapTone block at index 10. Exercise just the three test assets.
    for (i, m) in app.preset.modules.iter().enumerate() {
        if m.enabled {
            link.set_fx_power(i as u8, false).unwrap();
        }
    }
    for (i, cat, param, index) in [(4, 3, NAM_SLOT_PARAM_IDX, nam), (6, 6, CAB_IR_SLOT_PARAM_IDX, cab)] {
        let id = effect_id_for_model(cat, 0);
        link.select_fx(i, id).unwrap();
        link.set_fx_param(i, id, param as u8, f32::from(index + 1)).unwrap();
        link.set_fx_power(i, true).unwrap();
    }
    let assigned = link.assign_user_fx(fx, 7).unwrap();
    assert!(assigned.occupied && assigned.category == USER_FX_CAT_MOD);
    let id = opengp150_core::user_fx_effect_id(USER_FX_CAT_MOD, fx.into());
    link.set_fx_param(7, id, 1, 37.).unwrap();
    link.set_fx_power(7, true).unwrap();
    let snapshot = link.read_preset(None).unwrap();
    assert_eq!(snapshot.slot, 99);
    let m = &snapshot.modules;
    assert!(m[4].enabled && m[6].enabled && m[7].enabled);
    assert_eq!(m[4].effect_id, effect_id_for_model(3, 0));
    assert_eq!(m[4].params[NAM_SLOT_PARAM_IDX], f32::from(nam + 1));
    assert_eq!(m[6].params[CAB_IR_SLOT_PARAM_IDX], f32::from(cab + 1));
    assert_eq!(m[7].effect_id, id);
    assert_eq!(m[7].params[1], 37.);
    let diag = link.read_nam_diag().unwrap();
    let meter = link.custom_telemetry().unwrap();
    println!("NAM {} active={} loaded={} weight CRC {:08x} frames={} skips={}",
        diag.nam_slot, diag.nam_active, diag.nam_loaded, diag.weight_crc32, diag.nam_frames, diag.overrun_skips);
    assert!(diag.nam_active && diag.nam_loaded && diag.nam_slot == nam + 1);
    let mut expected = opengp150_core::nam::NamA2LiteEngine::zeroed();
    expected.decode_opnm(&r5_models().0).unwrap();
    assert_eq!(diag.weight_crc32, expected.weight_crc32);
    let summary = link.list_user_fx().unwrap()[fx as usize];
    assert_eq!(summary.flags & opengp150_core::OGFX_STATUS_FLAG_FAULTED, 0);
    println!("PASS 33C edits: NAM {}, IR {}, FX #{} depth 37, active {:03x}, DSP {:.1}%, flags {:x}",
        nam+1, cab+1, fx+1, meter.active_blocks_mask, meter.dsp_load_pct, summary.flags);
    let plugin = app.gp180_plugin_def(id, fx.into()).unwrap();
    assert_eq!(plugin.params[1].name, "Depth");
    app.ogp_payload().unwrap()
}

fn r5_switch(app: &mut OpenGp150App, slot: u16) -> OgpSharePayload {
    app.load_preset_slot(slot);
    assert_eq!(app.preset.slot, slot, "{}", app.status_msg);
    app.ogp_payload().unwrap()
}

fn r5_settings(app: &mut OpenGp150App, auto: bool, view: u8) {
    let link = app.link.as_mut().unwrap();
    let mut g = link.get_global().unwrap();
    if (g.auto_save_preset, g.startup_view) != (auto, view) {
        g.auto_save_preset = auto;
        g.startup_view = view;
        link.set_global(&g).unwrap();
        g = link.get_global().unwrap();
    }
    assert_eq!((g.auto_save_preset, g.startup_view), (auto, view));
    app.global = g;
}

#[test]
#[ignore = "Actual GP-180 R5 over USB. Requires a muted pedal on 1A and a fresh GP180_SUITE_DIR."]
fn gp180_r5_suite_usb() {
    use opengp150_core::{CUSTOM_LCD_SCREEN_COUNT, USER_FX_CAT_DST, USER_FX_CAT_MOD};
    let phase = std::env::var("GP180_SUITE_PHASE").unwrap();
    assert!(matches!(phase.as_str(), "read" | "stage" | "roundtrip" | "restore" | "play" | "recover"));
    let dir = PathBuf::from(std::env::var_os("GP180_SUITE_DIR").unwrap());
    let stage = matches!(phase.as_str(), "stage" | "roundtrip");
    let mut app = OpenGp150App::default();
    app.activate_link(TargetLink::Hardware(Link::connect(Some("OpenGP180")).unwrap()));
    assert!(app.gp180_r5() && !app.demo_mode, "{}", app.status_msg);
    let link = app.link.as_mut().unwrap();
    for (kind, names) in [(LibraryKind::Nam, &app.nam_slot_names), (LibraryKind::CabIr, &app.cab_slot_names)] {
        let slots = link.read_library_slots(kind).unwrap();
        assert_eq!(slots.len(), names.len());
        for (s, n) in slots.iter().zip(names) {
            assert_eq!(s.occupied, n.0);
        }
        println!("PASS {} table, {}/{} used", kind.label(), names.iter().filter(|n| n.0).count(), slots.len());
    }
    for (i, l) in app.custom_lcd_screens.iter().enumerate() {
        assert_eq!(l.screen_id as usize, i);
    }
    println!("PASS R5 USB, {} User FX, 3 layouts, P{:03}, Auto Save {}, start view {}",
        app.user_fx_slots.len(), app.preset.slot, app.global.auto_save_preset, app.global.startup_view);
    if phase == "read" { return; }

    let manifest = dir.join("r5-slots.bin");
    let backup = dir.join("r5-33c.ogp");
    let example = dir.join("r5-example.ogp");
    let load = |path: &PathBuf| OgpBundle::from_json(&fs::read_to_string(path).unwrap()).unwrap().payload;
    if stage {
        assert_eq!(app.preset.slot, 1);
        assert!(!manifest.exists() && !backup.exists() && !example.exists());
        let n = app.nam_slot_names.iter().rposition(|s| !s.0).expect("Need a free NAM slot") as u8;
        let c = app.cab_slot_names.iter().rposition(|s| !s.0).expect("Need a free IR slot") as u8;
        let f = app.user_fx_slots.iter().rposition(|s| !s.occupied).expect("Need a free FX slot") as u8;
        let (nam, ir) = r5_models();
        let plugin = r5_plugin(&dir);
        let original = app.ogp_payload().unwrap();
        fs::write(dir.join("r5-1a.ogp"), OgpBundle::from_payload(original.clone()).to_json()).unwrap();
        for layout in &app.custom_lcd_screens {
            let mut raw = [0; CustomLcdLayout::WIRE_LEN];
            layout.encode(&mut raw);
            fs::write(dir.join(format!("layout-{}.bin", layout.screen_id)), raw).unwrap();
        }
        let view = app.global.startup_view;
        fs::write(&manifest, [n, c, f, u8::from(app.global.auto_save_preset), view]).unwrap();
        println!("Testing empty NAM {}, IR {}, FX #{}", n+1, c+1, f+1);
        let link = app.link.as_mut().unwrap();
        r5_abort_partial(link, n, &nam);
        for (kind, index, name, data) in [(LibraryKind::Nam, n, NAM_NAME, nam), (LibraryKind::CabIr, c, IR_NAME, ir)] {
            link.upload_library_slot(kind, index.into(), name, &data).unwrap();
            link.write_slot_long_name(u8::from(kind == LibraryKind::CabIr), index, name).unwrap();
            println!("PASS {} upload and long name", kind.label());
        }
        link.upload_user_fx(f.into(), &plugin, |_,_| {}).unwrap();
        assert_eq!(link.classify_user_fx(f, USER_FX_CAT_DST).unwrap().category, USER_FX_CAT_DST);
        assert_eq!(link.classify_user_fx(f, USER_FX_CAT_MOD).unwrap().category, USER_FX_CAT_MOD);
        for sid in 0..CUSTOM_LCD_SCREEN_COUNT as u8 {
            let layout = r5_layout(sid);
            assert_eq!(link.set_custom_lcd_layout(&layout).unwrap(), layout);
        }
        assert_eq!(app.ogp_payload().unwrap(), original);
        println!("PASS SDK FX upload, classify, three layouts, active 1A unchanged");
    }
    let [n,c,f,auto,view]: [u8; 5] = fs::read(&manifest).unwrap().try_into().unwrap();
    let link = app.link.as_mut().unwrap();
    (app.nam_slot_names, app.cab_slot_names) = link.read_slot_long_names().unwrap();
    app.user_fx_slots = link.list_user_fx().unwrap();
    if phase != "recover" {
        assert_eq!(app.nam_slot_names[n as usize], (true, NAM_NAME.into()));
        assert_eq!(app.cab_slot_names[c as usize], (true, IR_NAME.into()));
        let (occupied, cat, name, params) = link.get_user_fx_params(f).unwrap();
        assert!(occupied && cat == USER_FX_CAT_MOD && name == FX_NAME && params.len() == 5);
        for sid in 0..CUSTOM_LCD_SCREEN_COUNT as u8 {
            assert_eq!(link.get_custom_lcd_layout_screen(sid).unwrap(), r5_layout(sid));
        }
        println!("PASS both names, plugin with five controls and all OGL3 layouts read back");
        r5_settings(&mut app, false, view);
        if stage {
            let before = r5_switch(&mut app, 99);
            fs::write(&backup, OgpBundle::from_payload(before.clone()).to_json()).unwrap();
            let patch = r5_patch(&mut app, [n,c,f]);
            fs::write(&example, OgpBundle::from_payload(patch).to_json()).unwrap();
            r5_switch(&mut app, 1);
            assert_eq!(r5_switch(&mut app, 99), before);
        } else {
            assert_eq!(r5_switch(&mut app, 99), load(&backup));
        }
        let patch = load(&example);
        assert!(app.apply_ogp_payload(&patch), "{}", app.status_msg);
        assert!(app.ogp_missing_assets.is_empty(), "{:?}", app.ogp_missing_assets);
        assert_eq!(app.ogp_payload().unwrap(), patch);
        println!("PASS .ogp import and export with all three asset references");
        if phase == "play" {
            println!("P099 test edit active, Auto Save OFF. Run restore after digital check.");
            return;
        }
    }
    if app.preset.slot != 1 { r5_switch(&mut app, 1); }
    if backup.exists() {
        let saved = load(&backup);
        if r5_switch(&mut app, 99) != saved {
            transfer(&mut app, &saved);
            assert_eq!(app.ogp_payload().unwrap(), saved);
        }
        r5_switch(&mut app, 1);
    }
    r5_settings(&mut app, auto != 0, view);
    if phase == "stage" {
        println!("PASS original 33C restored. Assets staged, P001 selected.");
        return;
    }
    let link = app.link.as_mut().unwrap();
    for sid in 0..CUSTOM_LCD_SCREEN_COUNT as u8 {
        let raw = fs::read(dir.join(format!("layout-{sid}.bin"))).unwrap();
        let original = CustomLcdLayout::decode(&raw).unwrap();
        let live = link.get_custom_lcd_layout_screen(sid).unwrap();
        if live != original {
            assert_eq!(live, r5_layout(sid), "Layout modified outside test");
            link.set_custom_lcd_layout(&original).unwrap();
            assert_eq!(link.get_custom_lcd_layout_screen(sid).unwrap(), original);
        }
    }
    let summary = link.list_user_fx().unwrap()[f as usize];
    if summary.occupied {
        assert_eq!(summary.name_str(), FX_NAME);
        assert!(!link.delete_user_fx(f).unwrap().occupied);
        assert!(!link.list_user_fx().unwrap()[f as usize].occupied);
    }
    for (kind, index, name) in [(LibraryKind::Nam, n, NAM_NAME), (LibraryKind::CabIr, c, IR_NAME)] {
        let slots = link.read_library_slots(kind).unwrap();
        let entry = &slots[index as usize];
        if entry.occupied {
            assert!(!entry.name.is_empty() && name.starts_with(&entry.name), "Unexpected asset: {}", entry.name);
            link.clear_gp180_slot(kind, index.into()).unwrap();
            assert!(!link.read_library_slots(kind).unwrap()[index as usize].occupied);
        }
    }
    assert_eq!(app.ogp_payload().unwrap(), load(&dir.join("r5-1a.ogp")));
    println!("PASS original 1A, 33C, Auto Save, startup view and 3 layouts restored, all test slots clear");
}
