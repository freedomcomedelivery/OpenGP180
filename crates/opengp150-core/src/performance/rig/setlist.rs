// SPDX-License-Identifier: GPL-3.0-only
//! The panel and Suite select the same entry in FwNode's setlist bank.
//! Rig owns recalls so a song cannot leave the GP-180 panel, D5 and DSP on
//! different presets. No flash writes occur inside the node guard.
use super::{Platform, Player, Rig, suite::Outcome, ui::SetlistAction};
use crate::{SCENE_COUNT, SETLIST_COUNT, SETLIST_MAX_SONGS, SongEntry};

impl<H: Platform> Rig<H> {
    // Share the normal settings journal. A burst of song changes produces
    // one write at most. Cancel a round trip only if we still own the timer.
    // A pending unrelated settings save always includes the latest position.
    fn set_position(&mut self, g: &mut crate::GlobalSettings, li: u8, si: u8, now: u32) {
        let old = [g.active_setlist_idx, g.active_song_idx];
        if old == [li, si] {
            return;
        }
        g.active_setlist_idx = li;
        g.active_song_idx = si;
        let initial = match (self.globals_due, self.ui.setlist_save.take()) {
            (None, _) => old,
            (Some(due), Some((own, origin))) if due == own => origin,
            _ => return,
        };
        self.globals_due = (initial != [li, si]).then_some(now.wrapping_add(500));
        self.ui.setlist_save = self.globals_due.map(|due| (due, initial));
    }

    pub(super) fn run_setlist(&mut self, p: &mut Player, now: u32) {
        match self.ui.setlist_action.take() {
            Some(SetlistAction::Jump(li, si)) => {
                // K1 can browse all eight lists, including empty ones. An
                // empty list leaves the current sound and tempo untouched.
                let empty = H::brief(|n| {
                    let Some(bank) = n.setlist_bank_ref() else {
                        return true;
                    };
                    if bank.lists[li as usize].song_count == 0 {
                        self.set_position(&mut n.global, li, 0, now);
                        return true;
                    }
                    false
                });
                if !empty {
                    self.jump_song(p, li, si, now);
                }
            }
            Some(SetlistAction::NextScene) => {
                H::brief(|n| {
                    let next = (n.active_scenes.active_scene as usize + 1) % SCENE_COUNT;
                    n.select_scene(next as u8);
                });
            }
            None => return,
        }
        self.full = true;
    }

    fn jump_song(&mut self, p: &mut Player, li: u8, si: u8, now: u32) -> bool {
        let Some(song) = H::brief(|n| {
            let list = n.setlist_bank_ref()?.lists.get(li as usize)?;
            (si < list.song_count).then(|| list.songs[si as usize])
        }) else {
            return false;
        };
        if p.save_open || p.commit || !(1..=super::SLOTS as u8).contains(&song.preset_idx) {
            return false;
        }
        if self.pending.is_some() {
            self.flush(p, true);
            if p.write_error {
                return false;
            }
        }

        H::brief(|n| {
            if n.global.preset_spillover {
                n.dsp.trigger_spillover(0.55);
            }
        });
        let dest = song.preset_idx - 1;
        p.recall(dest / 3, dest % 3);
        self.refresh(p);
        // GP-180 defers scene asset work. Only the real-time scene change
        // and the tempo handoff need this short audio guard.
        H::brief(|n| {
            self.set_position(&mut n.global, li, si, now);
            n.select_scene(song.default_scene);
            // Same rounding and effective limits as FwNode::select_setlist_song.
            // A zero override keeps the recalled preset clock.
            if song.bpm_tenths >= 400 {
                let bpm = (song.bpm_tenths + 5) / 10;
                n.sync_bpm_to_delays(bpm);
                p.bpm = n.drum.bpm as u8;
            }
        });
        self.full = true;
        true
    }

    /// CMD_CUSTOM_SETLIST (0x330E3). As on the GP-150, writes modify RAM
    /// until subcommand 3 saves the requested list. Return a chunk for every
    /// successful command, including a completed flash save.
    #[inline(never)]
    pub(super) fn suite_setlist(
        &mut self,
        p: &mut Player,
        mounted: bool,
        body: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> Outcome {
        let Some(&li) = body.get(1) else {
            return Outcome::Reject;
        };
        if li as usize >= SETLIST_COUNT {
            return Outcome::Reject;
        }
        let now = self.ui.midi_ms();
        let ok = match body {
            [0, _, start, count] => {
                (*start as usize) < SETLIST_MAX_SONGS && (1..=8).contains(count)
            }
            [1, _, 0xff, count, name @ ..]
                if name.len() == 16 && *count as usize <= SETLIST_MAX_SONGS =>
            {
                H::brief(|n| {
                    let Some(bank) = n.setlist_bank_mut_opt() else {
                        return false;
                    };
                    let list = &mut bank.lists[li as usize];
                    list.name.copy_from_slice(name);
                    list.song_count = *count;
                    list.songs[*count as usize..].fill(SongEntry::empty());
                    if n.global.active_setlist_idx == li {
                        let si = n.global.active_song_idx.min(count.saturating_sub(1));
                        self.set_position(&mut n.global, li, si, now);
                    }
                    true
                })
            }
            [1, _, si, preset, scene, lo, hi, name @ ..]
                if name.len() == 16
                    && (*si as usize) < SETLIST_MAX_SONGS
                    && (1..=super::SLOTS as u8).contains(preset)
                    && (*scene as usize) < SCENE_COUNT =>
            {
                let bpm_tenths = u16::from_le_bytes([*lo, *hi]);
                H::brief(|n| {
                    let Some(bank) = n.setlist_bank_mut_opt() else {
                        return false;
                    };
                    let list = &mut bank.lists[li as usize];
                    let song = &mut list.songs[*si as usize];
                    song.name.copy_from_slice(name);
                    song.preset_idx = *preset;
                    song.default_scene = *scene;
                    song.bpm_tenths = if bpm_tenths == 0 {
                        0
                    } else {
                        bpm_tenths.clamp(400, 3000)
                    };
                    list.song_count = list.song_count.max(*si + 1);
                    true
                })
            }
            [2, _, si] if (*si as usize) < SETLIST_MAX_SONGS => self.jump_song(p, li, *si, now),
            [3, _] if mounted => self.persist_setlist(li),
            _ => false,
        };
        if !ok {
            return Outcome::Reject;
        }
        let start = (body.get(2).copied().unwrap_or(0) as usize).min(SETLIST_MAX_SONGS - 1);
        let count = (body.get(3).copied().unwrap_or(8) as usize)
            .clamp(1, 8)
            .min(SETLIST_MAX_SONGS - start);
        let mut out = [0; 22 + 8 * SongEntry::WIRE_LEN];
        let filled = H::brief(|n| {
            let Some(bank) = n.setlist_bank_ref() else {
                return false;
            };
            let list = &bank.lists[li as usize];
            out[..6].copy_from_slice(&[
                li,
                n.global.active_setlist_idx,
                n.global.active_song_idx,
                list.song_count,
                start as u8,
                count as u8,
            ]);
            out[6..22].copy_from_slice(&list.name);
            for (song, dst) in list.songs[start..start + count]
                .iter()
                .zip(out[22..].chunks_exact_mut(SongEntry::WIRE_LEN))
            {
                song.encode_to(dst);
            }
            true
        });
        if !filled {
            return Outcome::Reject;
        }
        send(&out[..22 + count * SongEntry::WIRE_LEN]);
        Outcome::Packet
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::tests::{Board, boot};
    use super::*;
    use crate::{CMD_CUSTOM_SETLIST, SetlistBank, panel::Events};
    use std::{thread, vec::Vec};

    fn run(f: fn()) {
        thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    fn command(r: &mut Rig<Board>, p: &mut Player, body: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        match r.suite(p, true, 3, CMD_CUSTOM_SETLIST, body, |bytes| {
            out.extend_from_slice(bytes)
        }) {
            Outcome::Packet => Some(out),
            Outcome::Reject if out.is_empty() => None,
            _ => panic!("setlist expects a reply or rejection"),
        }
    }

    #[test]
    fn suite_chunks_and_song_activation_share_the_real_bank() {
        run(|| {
            let (mut r, mut p) = boot();
            let factory = SetlistBank::defaults();
            for (li, list) in factory.lists.iter().enumerate() {
                for start in [0, 8, 16, 24] {
                    let chunk = command(&mut r, &mut p, &[0, li as u8, start, 8]).unwrap();
                    assert_eq!(chunk.len(), 182);
                    assert_eq!(&chunk[..6], &[li as u8, 0, 0, list.song_count, start, 8]);
                    assert_eq!(&chunk[6..22], &list.name);
                    for (i, bytes) in chunk[22..].chunks_exact(SongEntry::WIRE_LEN).enumerate() {
                        assert_eq!(
                            SongEntry::decode_from(bytes),
                            list.songs[start as usize + i]
                        );
                    }
                }
            }
            let mut meta = [0; 20];
            meta[..4].copy_from_slice(&[1, 7, 255, 32]);
            meta[4..].copy_from_slice(b"Setlist number 8");
            command(&mut r, &mut p, &meta).unwrap();
            let mut row = [0; 23];
            row[..5].copy_from_slice(&[1, 7, 31, 99, 3]);
            row[5..7].copy_from_slice(&1275u16.to_le_bytes());
            row[7..].copy_from_slice(b"Song thirty two!");
            command(&mut r, &mut p, &row).unwrap();
            let reply = command(&mut r, &mut p, &[2, 7, 31]).unwrap();
            assert_eq!(&reply[..6], &[7, 7, 31, 32, 31, 1]);
            assert_eq!(&reply[6..22], &meta[4..]);
            assert_eq!(&reply[22..38], &row[7..]);
            assert_eq!(&reply[38..], &row[3..7]);
            assert_eq!((p.bank, p.preset, p.bpm), (32, 2, 128));
            Board::brief(|n| {
                assert_eq!((n.active_slot, n.active_scenes.active_scene), (99, 3));
                assert_eq!((n.dsp.tempo_bpm, n.drum.bpm), (128, 128));
            });
            row[4..7].fill(0);
            command(&mut r, &mut p, &row).unwrap();
            command(&mut r, &mut p, &[2, 7, 31]).unwrap();
            Board::brief(|n| {
                assert_eq!((n.active_slot, n.active_scenes.active_scene), (99, 0));
                assert_eq!(n.dsp.tempo_bpm, 120);
            });
            for invalid in [
                &[0, 8, 0, 8][..],
                &[0, 7, 32, 1],
                &[0, 7, 0, 9],
                &[2, 7, 32],
                &[2, 6, 0],
                &meta[..19],
                &row[..22],
            ] {
                assert!(command(&mut r, &mut p, invalid).is_none());
            }
            meta[3] = 0;
            command(&mut r, &mut p, &meta).unwrap();
            let empty = command(&mut r, &mut p, &[0, 7, 31, 8]).unwrap();
            assert_eq!(&empty[..6], &[7, 7, 0, 0, 31, 1]);
            assert_eq!(SongEntry::decode_from(&empty[22..]), SongEntry::empty());
            assert_eq!(p.bank, 32);
            assert_eq!(p.preset, 2);
        });
    }

    #[test]
    fn all_eight_lists_keep_every_song_across_cold_boot() {
        run(|| {
            let (mut r, mut p) = boot();
            let mut expected = SetlistBank::empty();
            for (li, list) in expected.lists.iter_mut().enumerate() {
                list.name.fill(b'A' + li as u8);
                list.song_count = 32;
                let mut meta = [0; 20];
                meta[..4].copy_from_slice(&[1, li as u8, 255, 32]);
                meta[4..].copy_from_slice(&list.name);
                command(&mut r, &mut p, &meta).unwrap();
                for (si, song) in list.songs.iter_mut().enumerate() {
                    let i = li * 32 + si;
                    *song = SongEntry::from_parts(
                        "Song",
                        (i % 99 + 1) as u8,
                        (i % 4) as u8,
                        400 + 10 * i as u16,
                    );
                    song.name[5] = b'A' + li as u8;
                    song.name[6] = b'0' + (si / 10) as u8;
                    song.name[7] = b'0' + (si % 10) as u8;
                    let mut row = [0; 23];
                    row[..5].copy_from_slice(&[
                        1,
                        li as u8,
                        si as u8,
                        song.preset_idx,
                        song.default_scene,
                    ]);
                    row[5..7].copy_from_slice(&song.bpm_tenths.to_le_bytes());
                    row[7..].copy_from_slice(&song.name);
                    command(&mut r, &mut p, &row).unwrap();
                }
                command(&mut r, &mut p, &[3, li as u8]).unwrap();
            }
            let (mut r, mut p) = boot();
            Board::brief(|n| assert_eq!(n.setlist_bank_ref().unwrap(), &expected));
            let mut update = [0; 20];
            update[..4].copy_from_slice(&[1, 3, 255, 0]);
            command(&mut r, &mut p, &update).unwrap();
            assert!(matches!(
                r.suite(&mut p, false, 3, CMD_CUSTOM_SETLIST, &[3, 3], |_| panic!()),
                Outcome::Reject
            ));
            let (mut r, mut p) = boot();
            Board::brief(|n| assert_eq!(n.setlist_bank_ref().unwrap(), &expected));
            command(&mut r, &mut p, &update).unwrap();
            command(&mut r, &mut p, &[3, 3]).unwrap();
            expected.lists[3] = crate::Setlist::empty();
            let _ = boot();
            Board::brief(|n| assert_eq!(n.setlist_bank_ref().unwrap(), &expected));
        });
    }

    #[test]
    fn position_persists_once_without_rewriting_presets_or_cancelling_other_settings() {
        run(|| {
            let (mut r, mut p) = boot();
            let before = r.preset_report(&p);
            let position =
                || Board::brief(|n| (n.global.active_setlist_idx, n.global.active_song_idx));
            command(&mut r, &mut p, &[2, 0, 1]).unwrap();
            r.control(&mut p, Events::default(), [0; 4], 250);
            command(&mut r, &mut p, &[2, 0, 2]).unwrap();
            r.background(&mut p, 749, true);
            assert_eq!(r.saves, [0, 0, 0]);
            r.background(&mut p, 750, true);
            assert_eq!(r.saves, [0, 1, 0]);
            assert_eq!(&r.preset_report(&p)[2..5], &before[2..5]);
            command(&mut r, &mut p, &[2, 0, 2]).unwrap();
            r.background(&mut p, 1500, true);
            assert_eq!(r.saves, [0, 1, 0]);
            let (mut r, mut p) = boot();
            assert_eq!(position(), (0, 2));
            assert_eq!((p.bank, p.preset), (0, 0));
            Board::brief(|n| {
                assert_eq!(n.active_scenes.active_scene, 0);
                n.global.cpu_mode = 1;
                r.ui.mode(n, &mut p, 4, 0);
            });
            r.globals_due = Some(800);
            r.control(&mut p, Events::default(), [0, 1, 0, 0], 100);
            assert_eq!(position(), (1, 0));
            r.control(&mut p, Events::default(), [0, 1, 0, 0], 200);
            assert_eq!(position(), (2, 0));
            assert_eq!(r.globals_due, Some(800));
            r.background(&mut p, 800, true);
            assert_eq!(r.saves, [0, 1, 0]);
            let _ = boot();
            assert_eq!(position(), (2, 0));
            Board::brief(|n| assert_eq!(n.global.cpu_mode, 1));
        });
    }

    #[test]
    fn panel_steps_songs_and_empty_lists_without_saving_scene_or_tempo() {
        run(|| {
            let (mut r, mut p) = boot();
            Board::with(|n| {
                n.global.auto_save_preset = true;
                n.global.preset_spillover = true;
                n.dsp.spillover_enabled = true;
                r.ui.mode(n, &mut p, 4, 0);
            });
            let mut now = 0;
            let mut input = |down, rising, falling, hold, knobs| {
                now += 25;
                r.control(
                    &mut p,
                    Events {
                        down,
                        rising,
                        falling,
                        hold,
                        ..Events::default()
                    },
                    knobs,
                    now,
                );
                r.background(&mut p, now, true);
            };
            let a = 1 << 17;
            let b = 1 << 18;
            let c = 1 << 19;
            let active = || {
                Board::brief(|n| {
                    (
                        n.global.active_setlist_idx,
                        n.global.active_song_idx,
                        n.active_slot,
                        n.active_scenes.active_scene,
                        n.dsp.tempo_bpm,
                    )
                })
            };
            input(a, a, 0, 0, [0; 4]);
            input(0, 0, a, 0, [0; 4]);
            assert_eq!(active(), (0, 3, 3, 3, 140));
            input(b, b, 0, 0, [0; 4]);
            input(0, 0, b, 0, [0; 4]);
            assert_eq!(active(), (0, 0, 1, 0, 124));
            input(0, 0, 0, 0, [2, 0, 0, 0]);
            assert_eq!(active(), (0, 2, 1, 2, 132));
            input(0, 0, 0, 0, [0; 4]);
            assert_eq!(active(), (0, 2, 1, 2, 132));
            Board::brief(|n| {
                assert_eq!(n.drum.bpm, 132);
                assert!(n.dsp.spillover_st.is_draining());
            });
            input(c, c, 0, 0, [0; 4]);
            input(c, 0, 0, c, [0; 4]);
            input(0, 0, c, 0, [0; 4]);
            assert_eq!(active(), (0, 2, 1, 3, 132));
            input(0, 0, 0, 0, [0, -1, 0, 0]);
            assert_eq!(active(), (7, 0, 1, 3, 132));
            input(0, 0, 0, 0, [0, 1, 0, 0]);
            assert_eq!(active(), (0, 0, 1, 0, 124));
            r.background(&mut p, 5000, true);
            assert_eq!(r.saves, [0; 3]);
            assert!(!r.edited && r.pending.is_none());
        });
    }
}
