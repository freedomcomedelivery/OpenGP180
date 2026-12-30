// SPDX-License-Identifier: GPL-3.0-only
//! D5 bank transactions. One complete request contains the entire intended
//! change. Neither a partial frame nor a GET can put the device in write mode.
use crate::performance::player::{BANKS, Bank, PATCH_BYTES, Player, SNAP};
use crate::{bt_proto::crc32_ieee, midi::d5::packed};

const READ: u8 = 0x30;
const REPLY: u8 = 0x31;
const WRITE: u8 = 0x32;
const SELECT: u8 = 0x34;
const LIVE: u8 = 127;
const ALL: u8 = 3;
const MAX_REPLY: usize = 22 + 3 * PATCH_BYTES;

#[derive(Clone, Copy)]
#[repr(u8)]
enum Error {
    Length = 1,
    Address,
    Crc,
    Stale,
    Patch,
    Profile,
    Storage,
    Busy,
}

// Only this small interface is accessible to the MIDI dispatcher. No
// caller-provided raw NOR addresses or global hardware settings.
pub trait Storage {
    fn generation(&self) -> u32;
    fn profile_valid(&mut self, index: u8) -> bool;
    fn commit(
        &mut self,
        expected: u32,
        data: &[u8],
        _bank: u8,
        _previous: &Bank,
        _patches: &Bank,
        _mask: u8,
    ) -> bool;
}

fn execute(
    player: &mut Player,
    store: &mut impl Storage,
    msg: &[u8],
    out: &mut [u8],
) -> Result<usize, Error> {
    use Error::*;
    let (op, bank, slot) = (msg[4], msg[5], msg[6]);
    if (bank as usize >= BANKS && !(op == READ && bank == LIVE))
        || slot > ALL
        || (op == SELECT && slot == ALL)
    {
        return Err(Address);
    }
    let range = if slot == ALL {
        0..3
    } else {
        slot as usize..slot as usize + 1
    };
    let n = range.len() * PATCH_BYTES;
    if op == READ {
        if msg.len() != 8 {
            return Err(Length);
        }
        for (patch, dst) in player.bank_data(bank)[range]
            .iter()
            .zip(out.chunks_exact_mut(PATCH_BYTES))
        {
            patch.write_midi(dst);
        }
        return Ok(n);
    }
    let count = if op == WRITE { n } else { 0 };
    if msg.len() != 18 + count {
        return Err(Length);
    }
    let end = 12 + count;
    if msg[end..end + 5] != packed(crc32_ieee(&msg[4..end])) {
        return Err(Crc);
    }
    let expected = store.generation();
    if msg[7..12] != packed(expected) {
        return Err(Stale);
    }
    if player.commit || player.save_open {
        return Err(Busy);
    }
    let mut candidate = *player.bank_data(bank);
    if op == WRITE {
        for (patch, bytes) in candidate[range.clone()]
            .iter_mut()
            .zip(msg[12..end].chunks_exact(PATCH_BYTES))
        {
            *patch = crate::performance::player::Patch::from_midi(bytes).ok_or(Patch)?;
        }
    }
    for patch in &candidate[range] {
        if patch.enabled & (1 << SNAP) != 0 && !store.profile_valid(patch.profile) {
            return Err(Profile);
        }
    }
    if op == SELECT {
        player.recall(bank, slot);
    } else {
        let mut changed = 0u8;
        for (i, (prev, next)) in player
            .bank_data(bank)
            .iter()
            .zip(candidate.iter())
            .enumerate()
        {
            if prev != next {
                changed |= 1 << i
            }
        }
        if changed != 0
            && !store.commit(
                expected,
                &player.bank_record(bank, &candidate),
                bank,
                player.bank_data(bank),
                &candidate,
                changed,
            )
        {
            return Err(Storage);
        }
        player.replace(bank, slot, candidate);
    }
    Ok(0)
}

pub fn process(
    player: &mut Player,
    store: &mut impl Storage,
    msg: &[u8],
    send: impl FnOnce(&[u8]),
) -> bool {
    if !matches!(
        msg,
        [
            0xf0,
            0x7d,
            b'G',
            b'P',
            READ | WRITE | SELECT,
            _,
            _,
            ..,
            0xf7
        ]
    ) || msg[1..msg.len() - 1].iter().any(|&v| v >= 128)
    {
        return false;
    }
    let mut response = [0; MAX_REPLY];
    response[..5].copy_from_slice(&[0xf0, 0x7d, b'G', b'P', REPLY]);
    response[5..8].copy_from_slice(&msg[4..7]);
    let n = match execute(player, store, msg, &mut response[16..]) {
        Ok(n) => n,
        Err(err) => {
            response[8] = err as u8;
            0
        }
    };
    response[9] = player.bank;
    response[10] = player.preset;
    response[11..16].copy_from_slice(&packed(store.generation()));
    let end = 16 + n;
    let crc = packed(crc32_ieee(&response[4..end]));
    response[end..end + 5].copy_from_slice(&crc);
    response[end + 5] = 0xf7;
    send(&response[..end + 6]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::performance::player::{PRESETS, Patch, RECORD};
    use alloc::{vec, vec::Vec};

    #[derive(Default)]
    struct Store {
        fail: bool,
        attempts: usize,
        generation: u32,
        bytes: Vec<u8>,
    }

    impl Storage for Store {
        fn generation(&self) -> u32 {
            self.generation
        }
        fn profile_valid(&mut self, _: u8) -> bool {
            true
        }
        fn commit(
            &mut self,
            expected: u32,
            data: &[u8],
            _bank: u8,
            _previous: &Bank,
            _patches: &Bank,
            _mask: u8,
        ) -> bool {
            assert_eq!(expected, self.generation);
            self.attempts += 1;
            if self.fail {
                return false;
            }
            self.bytes = data.to_vec();
            self.generation += 1;
            true
        }
    }

    fn write(p: &mut Player, store: &mut Store, bank: u8, slot: u8, patches: &[Patch]) -> u8 {
        let mut msg = vec![0xf0, 0x7d, b'G', b'P', WRITE, bank, slot];
        msg.extend(packed(store.generation));
        for patch in patches {
            let mut data = [0; PATCH_BYTES];
            patch.write_midi(&mut data);
            msg.extend(data);
        }
        msg.extend(packed(crc32_ieee(&msg[4..])));
        msg.push(0xf7);
        let mut reply = Vec::new();
        let mut rx = crate::performance::remote::Requests::new();
        rx.push(&msg);
        rx.banks(p, store, |r| reply.extend_from_slice(r));
        rx.drain(p, |_| panic!(), |_| panic!("second reply to WRITE"));
        assert_eq!(reply.len(), 22);
        assert_eq!(reply[11..16], packed(store.generation));
        reply[8]
    }

    #[test]
    fn name_editor_blocks_ble_mutations_but_keeps_readback_available() {
        let mut p = Player::new();
        p.save_open = true;
        p.target_bank = 2;
        p.slot = 1;
        let mut store = Store::default();
        assert_eq!(
            write(&mut p, &mut store, 0, 0, &[PRESETS[1]]),
            Error::Busy as u8
        );
        let mut select = vec![0xf0, 0x7d, b'G', b'P', SELECT, 1, 2];
        select.extend(packed(store.generation));
        select.extend(packed(crc32_ieee(&select[4..])));
        select.push(0xf7);
        assert!(process(&mut p, &mut store, &select, |msg| assert_eq!(
            msg[8],
            Error::Busy as u8
        )));
        let read = [0xf0, 0x7d, b'G', b'P', READ, LIVE, ALL, 0xf7];
        assert!(process(&mut p, &mut store, &read, |msg| {
            assert_eq!(msg[8], 0);
            assert_eq!(msg.len(), MAX_REPLY);
        }));
        assert_eq!((p.bank, p.preset, p.target_bank, p.slot), (0, 0, 2, 1));
        assert!(p.save_open && !p.commit);
        assert_eq!(store.attempts, 0);
    }

    #[test]
    fn failed_commit_leaves_active_patch_and_bank_untouched() {
        let mut p = Player::new();
        p.recall(2, 1);
        for b in [0xb0, 24, 127, 64, 127] {
            p.midi(b);
        }
        p.cursor = Some(83);
        p.profile_error = 2;
        let live = *p.bank_data(LIVE);
        let before = p.record();
        let mut store = Store {
            fail: true,
            generation: 127,
            ..Default::default()
        };
        let bank = [PRESETS[2]; 3];
        for (slot, data) in [(1, &bank[..1]), (ALL, &bank[..])] {
            assert_eq!(
                write(&mut p, &mut store, 2, slot, data),
                Error::Storage as u8
            );
            assert_eq!(p.bank_data(2), &PRESETS);
            assert_eq!(p.bank_data(LIVE), &live);
            assert_eq!(p.record(), before);
            assert_eq!(
                (p.bank, p.preset, p.cursor, p.profile_error),
                (2, 1, Some(83), 2)
            );
        }
        assert_eq!((store.attempts, store.generation), (2, 127));
    }

    #[test]
    fn imports_keep_unsaved_edits_live_and_boot_globals_persistent() {
        let mut p = Player::new();
        p.recall(2, 1);
        p.volume = 29;
        p.bpm = 134;
        p.saved(true);
        let saved = p.record();
        p.recall(1, 0);
        for b in [0xb0, 24, 127, 0xc0, 2, 0xb0, 78, 19, 7, 0, 64, 127] {
            p.midi(b);
        }
        p.bpm = 95;
        let mut live = *p.bank_data(LIVE);
        assert_ne!(live[0], PRESETS[0]);
        assert_ne!(live[2], PRESETS[2]);
        let edited = p.record();
        let mut store = Store::default();
        let mut bank = PRESETS;
        bank[1].output = 82;
        assert_eq!(write(&mut p, &mut store, 1, 1, &bank[1..2]), 0);
        live[1] = bank[1];
        assert_eq!(p.bank_data(LIVE), &live);
        assert_eq!(p.bank_data(1), &bank);
        assert_eq!(store.bytes[4..16], saved[4..16]);
        let mut reboot = Player::new();
        assert!(reboot.restore(&store.bytes));
        assert_eq!(reboot.bank_data(1), &bank);
        let other = [PRESETS[1]; 3];
        assert_eq!(write(&mut p, &mut store, 0, ALL, &other), 0);
        assert_eq!(p.bank_data(LIVE), &live);
        assert_eq!((p.bank, p.preset), (1, 2));
        assert_eq!(p.record()[4..16], edited[4..16]);
        assert_eq!(store.bytes[4..16], saved[4..16]);
        assert!(reboot.restore(&store.bytes));
        assert_eq!(
            (reboot.bank, reboot.preset, reboot.volume, reboot.bpm),
            (2, 1, 29, 134)
        );
        assert_eq!(reboot.bank_data(0), &other);
        assert_eq!(reboot.bank_data(1), &bank);
        assert_eq!(reboot.bank_data(2), &PRESETS);
    }

    #[test]
    fn malformed_odp3_never_partially_restores_earlier_banks() {
        let mut src = Player::new();
        src.replace(0, ALL, [PRESETS[2]; 3]);
        src.replace(1, ALL, [PRESETS[1]; 3]);
        src.recall(1, 2);
        src.volume = 67;
        let good = src.record();
        assert!(Player::new().restore(&good));
        let mut p = Player::new();
        let initial = p.record();
        for n in [0, 4, 108, 180, RECORD - 1] {
            assert!(!p.restore(&good[..n]));
        }
        let mut oversized = good.to_vec();
        oversized.push(0);
        assert!(!p.restore(&oversized));
        // A malformed third patch of the last bank must invalidate all 492 bytes.
        let last = RECORD - PATCH_BYTES;
        for (offset, value) in [
            (14, BANKS as u8),
            (15, 1),
            (180, 128),
            (last + 1, 32),
            (last + 2, 101),
            (last + 14, good[last + 15]),
            (last + 25, 12),
            (last + 26, 100),
            (last + 27, 101),
            (last + 28, 101),
            (RECORD - 1, 101),
        ] {
            let mut bad = good;
            bad[offset] = value;
            assert!(!p.restore(&bad), "accepted bad ODP3 byte {offset}");
            assert_eq!(p.record(), initial);
            assert_eq!(p.bank_data(LIVE), &PRESETS);
        }
    }
}
