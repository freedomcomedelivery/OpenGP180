// SPDX-License-Identifier: GPL-3.0-only
use super::super::{suite::Outcome, *};
use super::{Board, boot};
use crate::fw_node::FwSysExReceiver;
use super::std::{thread, vec::Vec};

fn large(test: fn()) {
    thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn suite_import_validates_the_whole_graph_and_publishes_after_nor() {
    large(|| {
        let (mut r, mut p) = boot();
        let initial = r.preset_report(&p);
        let mut data = [0; PRESET_LEN + PresetScenes::WIRE_LEN];
        assert!(matches!(
            r.suite(
                &mut p,
                true,
                3,
                og::CMD_PRESET_READ,
                &[0x11, 0x30, 2, 0, 255, 255, 1],
                |raw| data[..PRESET_LEN].copy_from_slice(raw)
            ),
            Outcome::Packet
        ));
        assert!(matches!(
            r.suite(&mut p, true, 3, og::CMD_CUSTOM_SCENES, &[0], |sc| data
                [PRESET_LEN..]
                .copy_from_slice(sc)),
            Outcome::Packet
        ));
        assert_eq!(r.preset_report(&p), initial);
        assert_eq!(data[4], 1);
        p.recall(32, 2);
        r.refresh(&mut p);
        let last = r.preset_report(&p);
        let mut save = [0u8; 24];
        save[4] = 99;
        save[8..13].copy_from_slice(b"Punky");
        let apply = |r: &mut Rig<Board>, p: &mut Player, bytes: &[u8]| {
            matches!(
                r.suite(p, true, 0, og::CMD_GP180_APPLY_PRESET, bytes, |_| panic!()),
                Outcome::Ack
            )
        };
        // Reject stale slot, duplicate order, non-finite extension param and bad scenes.
        assert!(!apply(&mut r, &mut p, &data));
        data[4] = 99;
        let mut bad = data;
        bad[0x78] = data[0x79];
        assert!(!apply(&mut r, &mut p, &bad));
        let off = og::preset_param_offset(4, 17);
        bad = data;
        bad[off..off + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(!apply(&mut r, &mut p, &bad));
        bad = data;
        *bad.last_mut().unwrap() ^= 1;
        assert!(!apply(&mut r, &mut p, &bad));
        assert_eq!(r.preset_report(&p), last);
        assert!(Board::brief(|n| r.saved[98].preset.matches(n)));
        assert!(apply(&mut r, &mut p, &data));
        let commit = |r: &mut Rig<Board>, p: &mut Player| {
            matches!(
                r.suite(p, true, 0, og::CMD_PRESET_SAVE, &save, |_| panic!()),
                Outcome::Ack
            )
        };
        super::NOR.with_borrow_mut(|v| v.fail = true);
        assert!(!commit(&mut r, &mut p));
        assert_eq!(&r.preset_report(&p)[2..5], &last[2..5]);
        super::NOR.with_borrow_mut(|v| v.fail = false);
        assert!(commit(&mut r, &mut p));
        let (mut r, mut p) = boot();
        assert_eq!(r.active, 0);
        assert_eq!(&r.preset_report(&p)[2..5], &initial[2..5]);
        p.recall(32, 2);
        r.refresh(&mut p);
        assert_eq!(&r.preset_report(&p)[2..4], &initial[2..4]);
    });
}

#[test]
fn usb_suite_frames_share_the_port_but_never_the_updater() {
    large(|| {
        let (mut r, mut p) = boot();
        let mut editor = Editor::new();
        let initial = r.preset_report(&p);
        let mut run = |cmd, body: &[u8], corrupt| {
            let mut replies = Vec::new();
            FwSysExReceiver::reply(3, cmd, body, 9, &mut |frame| {
                for (i, &b) in frame.iter().enumerate() {
                    let b = if corrupt && i == 2 { b ^ 1 } else { b };
                    assert!(!editor.byte(b, &mut r, &mut p, true, |s| replies.push(s.to_vec())));
                }
            });
            replies
        };
        assert!(run(og::CMD_SESSION_OPEN, &[], true).is_empty());
        assert_eq!(run(og::CMD_SESSION_OPEN, &[], false).len(), 1);
        for cmd in [
            og::CMD_CUSTOM_FACTORY_RESET,
            og::CMD_FW_UPDATE_START,
            og::CMD_CUSTOM_FL_TEST_SECTOR,
        ] {
            let out = run(cmd, &[], false);
            assert_eq!(&out[0][5..8], &[0, 1, 9]);
        }
        let mut host = FwSysExReceiver::new();
        let frames = run(og::CMD_PRESET_READ, &[0x11, 0x30, 2, 0, 255, 255, 1], false);
        assert_eq!(frames.len(), (PRESET_LEN + 8).div_ceil(120));
        for (i, f) in frames.iter().enumerate() {
            if let Some((sub, cmd, bytes, tag)) = host.decode_frame(f, |_| panic!(), true).unwrap()
            {
                assert_eq!(i + 1, frames.len());
                assert_eq!((sub, cmd, tag), (3, og::CMD_PRESET_READ, 9));
                assert_eq!(&bytes[0x2c..0x31], b"Punky");
            } else {
                assert!(i + 1 < frames.len());
            }
        }
        assert_eq!(r.preset_report(&p), initial);
    });
}
