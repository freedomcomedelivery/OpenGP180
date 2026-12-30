// SPDX-License-Identifier: GPL-3.0-only
//! Mapping for the D5 protocol. USB input, radio input, readback
//! and unsolicited panel feedback must all agree on controller numbers,
//! including the two unassigned knobs on the native SnapTone slot.

use super::{MidiMessage, cc_percent};
use crate::BLOCK_COUNT;

pub const SNAP: u8 = 10;
const _: () = assert!(BLOCK_COUNT == 12);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    Master,
    Bypass,
    Parameter { block: u8, knob: u8 },
    Profile,
    Output,
    Power(u8),
    Position(u8),
}

impl Control {
    pub fn from_cc(cc: u8) -> Option<Self> {
        Some(match cc {
            7 => Self::Master,
            20..=31 => Self::Parameter {
                block: cc - 20,
                knob: 0,
            },
            32 => Self::Profile,
            33 => Self::Output,
            40..=51 => Self::Power(cc - 40),
            52..=63 => Self::Position(cc - 52),
            64 => Self::Bypass,
            70..=93 => {
                let block = (cc - 70) % BLOCK_COUNT as u8;
                if block == SNAP {
                    return None;
                }
                Self::Parameter {
                    block,
                    knob: 1 + (cc - 70) / BLOCK_COUNT as u8,
                }
            }
            _ => return None,
        })
    }

    /// Report MASTER and bypass first. A program change replaces all patch
    /// parameters, so sending those controllers too would overwrite the recall.
    pub fn feedback_ids(program_changed: bool) -> impl Iterator<Item = u8> {
        [7, 64].into_iter().chain(
            (20..=63)
                .chain(70..=93)
                .take_while(move |_| !program_changed),
        )
    }

    /// Return the control and its value in native units. Reject out-of-range
    /// profile and chain positions without clamping to another destination.
    pub fn decode(cc: u8, val: u8) -> Option<(Self, u8)> {
        let control = Self::from_cc(cc)?;
        let value = match control {
            Self::Power(_) | Self::Bypass => u8::from(val >= 64),
            Self::Master | Self::Parameter { .. } | Self::Output => cc_percent(val),
            Self::Profile if val < 100 => val,
            Self::Position(_) if val < BLOCK_COUNT as u8 => val,
            _ => return None,
        };
        Some((control, value))
    }

    pub fn encode(self, value: u8) -> u8 {
        match self {
            Self::Power(_) | Self::Bypass => {
                if value != 0 {
                    127
                } else {
                    0
                }
            }
            // Smallest CC which decodes back to this percent.
            Self::Master | Self::Parameter { .. } | Self::Output => {
                (u16::from(value) * 127).div_ceil(100) as u8
            }
            Self::Profile | Self::Position(_) => value,
        }
    }
}

/// The D5 protocol always sends feedback on MIDI channel one.
pub fn feedback(message: MidiMessage, send: impl FnOnce(&[u8])) {
    let (bytes, len) = message.wire_bytes();
    send(&bytes[..len as usize]);
}

/// Status counters, generations and CRCs use the same 7-bit little-endian packing.
pub fn packed(value: u32) -> [u8; 5] {
    core::array::from_fn(|i| ((value >> (7 * i)) & 127) as u8)
}
