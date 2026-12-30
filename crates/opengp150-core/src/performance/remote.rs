// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 BLE feedback, bank messages and diagnostics. The USB SAVE and audio probe
//! parsers are deliberately not part of the Bluetooth command path.
use crate::midi::{
    MidiMessage,
    d5::{Control, feedback},
};
use crate::performance::player::{Patch, Player};

/// Universal non-real-time Device Inquiry, device 0, educational ID 7D,
/// family "GP", model 180 (14-bit LE), OpenGP180 release 04.07.
const IDENTITY: [u8; 15] = [
    0xf0, 0x7e, 0, 6, 2, 0x7d, b'G', b'P', 52, 1, 4, 7, 0, 0, 0xf7,
];

#[derive(PartialEq)]
pub struct State {
    patch: Patch,
    bank: u8,
    preset: u8,
    volume: u8,
    bypass: bool,
}

impl State {
    pub fn capture(p: &Player) -> Self {
        Self {
            patch: p.patch(),
            bank: p.bank,
            preset: p.preset,
            volume: p.volume,
            bypass: p.bypass,
        }
    }

    fn cc(&self, id: u8) -> Option<u8> {
        let control = Control::from_cc(id)?;
        let p = &self.patch;
        let value = match control {
            Control::Master => self.volume,
            Control::Bypass => u8::from(self.bypass),
            Control::Parameter { block, knob: 0 } => p.params[block as usize],
            Control::Parameter { block, knob } => p.local[knob as usize - 1][block as usize],
            Control::Profile => p.profile,
            Control::Output => p.output,
            Control::Power(block) => u8::from(p.enabled & (1 << block) != 0),
            Control::Position(block) => p.position(block) as u8,
        };
        Some(control.encode(value))
    }

    /// PC replaces the whole patch. Do not replay its contents as a
    /// burst of CC edits. MASTER and bypass are independent of the patch.
    pub fn changes(&self, prev: &Self, mut send: impl FnMut(&[u8])) {
        if self == prev {
            return;
        }
        let bank_changed = self.bank != prev.bank;
        let pc = bank_changed || self.preset != prev.preset;
        if bank_changed {
            feedback(
                MidiMessage::ControlChange {
                    ch: 0,
                    cc: 0,
                    val: self.bank,
                },
                &mut send,
            );
        }
        if pc {
            feedback(
                MidiMessage::ProgramChange {
                    ch: 0,
                    pgm: self.preset,
                },
                &mut send,
            );
        }
        for id in Control::feedback_ids(pc) {
            if let Some(val) = self.cc(id)
                && prev.cc(id) != Some(val)
            {
                feedback(MidiMessage::ControlChange { ch: 0, cc: id, val }, &mut send);
            }
        }
    }
}

// Keep the DMA state borrow short. Copy requests until the next foreground
// dispatch, where querying counters and queueing replies is safe. No heap.
const MAX: usize = 276;
const SLOTS: usize = 8;
pub struct Requests {
    frames: [[u8; MAX]; SLOTS],
    lens: [u16; SLOTS],
    used: usize,
    pub received: u32,
    pub ignored: u32,
    pub full: u32,
    pub last: u32,
}
impl Requests {
    pub const fn new() -> Self {
        Self {
            frames: [[0; MAX]; SLOTS],
            lens: [0; SLOTS],
            used: 0,
            received: 0,
            ignored: 0,
            full: 0,
            last: 0,
        }
    }
    pub fn push(&mut self, msg: &[u8]) {
        self.received = self.received.wrapping_add(1);
        self.last = msg.len() as u32 | (u32::from(msg.get(4).copied().unwrap_or(0)) << 16);
        if msg.len() > MAX || msg.len() < 2 || msg[1..msg.len() - 1].iter().any(|&v| v >= 128) {
            self.ignored = self.ignored.wrapping_add(1);
        } else if self.used == SLOTS {
            self.full = self.full.wrapping_add(1);
        } else {
            self.frames[self.used][..msg.len()].copy_from_slice(msg);
            self.lens[self.used] = msg.len() as u16;
            self.used += 1;
        }
    }
    pub fn clear(&mut self) {
        self.used = 0;
    }
    /// Process bank operations before publishing this cycle's diagnostic
    /// reports. A response is queued only after commit and NOR readback.
    pub fn banks(
        &mut self,
        p: &mut Player,
        storage: &mut impl crate::performance::bank::Storage,
        mut send: impl FnMut(&[u8]),
    ) {
        for i in 0..self.used {
            let msg = &self.frames[i][..self.lens[i] as usize];
            if crate::performance::bank::process(p, storage, msg, &mut send) {
                self.lens[i] = 0;
            }
        }
    }
    pub fn drain(
        &mut self,
        p: &Player,
        report: impl Fn(u8) -> [u8; 66],
        mut send: impl FnMut(&[u8]),
    ) {
        for i in 0..self.used {
            let msg = &mut self.frames[i][..self.lens[i] as usize];
            match *msg {
                [] => {} // already handled as a bank operation
                [0xf0, 0x7e, 0 | 0x7f, 6, 1, 0xf7] => send(&IDENTITY),
                [
                    0xf0,
                    0x7d,
                    b'G',
                    b'P',
                    q @ (1 | 3 | 9 | 15 | 25 | 27 | 29 | 31),
                    0xf7,
                ] => send(&report(q)),
                // Ping with user token. Use a different reply opcode so
                // feeding a notification back cannot start an echo loop.
                [0xf0, 0x7d, b'G', b'P', 0x23, .., 0xf7] => {
                    msg[4] = 0x24;
                    send(msg);
                }
                [0xf0, 0x7d, b'G', b'P', 0x25, 0xf7] => feedback(
                    MidiMessage::ProgramChange {
                        ch: 0,
                        pgm: p.preset,
                    },
                    &mut send,
                ),
                [0xf0, 0x7d, b'G', b'P', 0x25, cc, 0xf7] => {
                    if let Some(v) = State::capture(p).cc(cc) {
                        feedback(MidiMessage::ControlChange { ch: 0, cc, val: v }, &mut send);
                    } else {
                        self.ignored = self.ignored.wrapping_add(1);
                    }
                }
                _ => self.ignored = self.ignored.wrapping_add(1),
            }
        }
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::performance::player::status_frame;
    use alloc::vec::Vec;

    #[test]
    fn bank_change_feedback_includes_address_even_between_identical_patches() {
        let mut a = Player::new();
        let mut b = Player::new();
        for bank in [32, 3, 0] {
            let old = State::capture(&a);
            a.recall(bank, 0);
            let mut bytes = Vec::new();
            State::capture(&a).changes(&old, |m| bytes.extend_from_slice(m));
            assert_eq!(bytes, [0xb0, 0, bank, 0xc0, 0]);
            for byte in bytes {
                b.ble(byte);
            }
            assert_eq!((b.bank, b.preset), (bank, 0));
        }
    }

    #[test]
    fn pc_and_cc_feedback_round_trip() {
        let mut a = Player::new();
        let mut b = Player::new();
        let initial = State::capture(&a);
        for cc in (0..=127).filter(|&c| initial.cc(c).is_some()) {
            for val in 0..=127 {
                let old = State::capture(&a);
                for v in [0xb0, cc, val] {
                    a.midi(v);
                }
                State::capture(&a).changes(&old, |bytes| {
                    assert_eq!(bytes[0], 0xb0);
                    for &v in bytes {
                        b.ble(v);
                    }
                });
                assert_eq!(a.volume, b.volume);
                assert_eq!(a.bypass, b.bypass);
                assert_eq!(a.patch(), b.patch(), "CC {cc} val {val}");
            }
        }
        let old = State::capture(&a);
        a.midi(0xc0);
        a.midi(1);
        let mut out = Vec::new();
        State::capture(&a).changes(&old, |m| out.extend_from_slice(m));
        assert_eq!(out, [0xc0, 1, 0xb0, 64, 0]);
    }

    #[test]
    fn bluetooth_queries_never_commit_or_start_audio_probes() {
        let p = Player::new();
        let mut rx = Requests::new();
        for q in 0..=127 {
            rx.push(&[0xf0, 0x7d, b'G', b'P', q, 0xf7]);
            let mut seen = false;
            rx.drain(
                &p,
                |id| {
                    assert_eq!(q, id);
                    status_frame([0; 12])
                },
                |_| seen = true,
            );
            assert_eq!(
                seen,
                matches!(q, 1 | 3 | 9 | 15 | 25 | 27 | 29 | 31 | 35 | 37)
            );
        }
        rx.push(&[0xf0, 0x7d, b'G', b'P', 13, b'S', b'A', b'V', b'E', 0, 0xf7]);
        rx.push(&[0xf0, 0x7e, 1, 6, 1, 0xf7]);
        rx.push(&[0xf0, 0x7d, b'G', b'P', 1, 0, 0xf7]);
        rx.drain(&p, |_| panic!(), |_| panic!());
        assert!(!p.commit);
        for id in [0, 127] {
            rx.push(&[0xf0, 0x7e, id, 6, 1, 0xf7]);
        }
        rx.drain(&p, |_| panic!(), |m| assert_eq!(m, IDENTITY));
    }

    #[test]
    fn bounded_ordered_replies_and_session_reset() {
        let p = Player::new();
        let mut rx = Requests::new();
        let mut ping = [0; MAX];
        ping[..5].copy_from_slice(&[0xf0, 0x7d, b'G', b'P', 35]);
        ping[MAX - 1] = 0xf7;
        for i in 0..=SLOTS {
            ping[5] = i as u8;
            rx.push(&ping);
        }
        rx.push(&[0; MAX + 1]);
        let mut n = 0;
        rx.drain(
            &p,
            |_| panic!(),
            |m| {
                assert_eq!(m.len(), MAX);
                assert_eq!(&m[4..6], &[36, n]);
                n += 1;
            },
        );
        assert_eq!((n, rx.ignored, rx.full), (SLOTS as u8, 1, 1));
        rx.push(&ping);
        rx.clear();
        rx.drain(&p, |_| panic!(), |_| panic!());
    }
}
