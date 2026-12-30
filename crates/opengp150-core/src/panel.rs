// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 panel decoder and time-domain input processing.
//! Serial transforms follow OpenGP180_Port_Kit.
#![forbid(unsafe_code)]

/// Bits presented to the stock button event handler.
pub const BUTTON_MASK: u32 = 0x030f_ffff;

/// Serial bytes in exchange order. Boolean inputs are raw levels (true = high).
/// The fourth received byte is discarded by the stock routine.
pub const fn pressed(rx: [u8; 4], gpio1_24: bool, gpio1_26: bool) -> u32 {
    let pins = (gpio1_24 as u8) | ((gpio1_26 as u8) << 1);
    !u32::from_le_bytes([rx[0], rx[1], rx[2], pins]) & BUTTON_MASK
}

/// Output snapshot. No default pin level is implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Output {
    pub tx: [u8; 4],
    pub gpio2_15: bool,
}

impl Output {
    /// Compute one logical LED update. ID 10 uses a separate pin.
    /// The serial fields are active-low. Unknown IDs leave all bits intact.
    pub const fn with_led(mut self, id: u8, value: u8) -> Self {
        let (shift, mask) = match id {
            0..=7 => (24 + id, 1u32),
            8 | 9 | 11 | 12 => (8 + id, 1),
            10 => {
                self.gpio2_15 = value != 0;
                return self;
            }
            13 => (8, 7),
            14 => (11, 7),
            15 => (0, 7),
            _ => return self,
        };
        let old = u32::from_le_bytes(self.tx);
        let bits = (!(value as u32) & mask) << shift;
        self.tx = ((old & !(mask << shift)) | bits).to_le_bytes();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_unused_inputs() {
        assert_eq!(pressed([0, 0, 0xf0, 0xff], false, false), BUTTON_MASK);
        assert_eq!(pressed([0xff, 0xff, 0x0f, 0], true, true), 0);
        assert_eq!(pressed([0xff; 4], false, true), 1 << 24);
        assert_eq!(pressed([0xff; 4], true, false), 1 << 25);
    }

    #[test]
    fn reserved_bits_survive_updates() {
        // Unassigned TX bits, including bit 18 (ID 10 is a direct GPIO).
        const RESERVED: u32 = 0x00e4_c0f8;
        for initial in [0u32, u32::MAX, 0x9bc7_6d43] {
            let start = Output {
                tx: initial.to_le_bytes(),
                gpio2_15: true,
            };
            for id in 0..=u8::MAX {
                for value in 0..8 {
                    let after = start.with_led(id, value);
                    assert_eq!((initial ^ u32::from_le_bytes(after.tx)) & RESERVED, 0);
                    if id != 10 {
                        assert_eq!(start.gpio2_15, after.gpio2_15);
                    }
                    if id >= 16 {
                        assert_eq!(start, after);
                    }
                }
            }
        }
    }
}

/// Input thresholds used by the GP-180 firmware.
pub const FILTER_MS: u32 = 8;
pub const HOLD_MS: u32 = 500;

/// One scan. `down` is the filtered level, `hold` a one-shot event per input.
/// `combo` carries all stable participants as long as two or more remain down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Events {
    pub raw: u32,
    pub down: u32,
    pub rising: u32,
    pub falling: u32,
    pub hold: u32,
    pub combo: u32,
}

/// Keep this outside the preset so a load cannot synthesize fresh presses.
/// Sampling is per-line. Bounce on one input never defers unrelated buttons.
#[derive(Clone, Copy, Debug, Default)]
pub struct Panel180 {
    sample: u32,
    down: u32,
    held: u32,
    changed_at: [u32; 26],
    down_at: [u32; 26],
}

impl Panel180 {
    pub const fn new() -> Self {
        Self {
            sample: 0,
            down: 0,
            held: 0,
            changed_at: [0; 26],
            down_at: [0; 26],
        }
    }

    pub fn scan(&mut self, rx: [u8; 4], gpio1_24: bool, gpio1_26: bool, now_ms: u32) -> Events {
        let raw = pressed(rx, gpio1_24, gpio1_26);
        let previous = self.down;
        let mut hold = 0;
        let mut pending = raw | self.sample | self.down;
        while pending != 0 {
            let index = pending.trailing_zeros() as usize;
            let bit = 1 << index;
            pending &= !bit;
            if (raw ^ self.sample) & bit != 0 {
                self.changed_at[index] = now_ms;
            } else if (raw ^ self.down) & bit != 0
                && now_ms.wrapping_sub(self.changed_at[index]) >= FILTER_MS
            {
                self.down ^= bit;
                self.held &= !bit;
                self.down_at[index] = now_ms;
            }
            if self.down & raw & !self.held & bit != 0
                && now_ms.wrapping_sub(self.down_at[index]) >= HOLD_MS
            {
                self.held |= bit;
                hold |= bit;
            }
        }
        self.sample = raw;
        Events {
            raw,
            down: self.down,
            rising: self.down & !previous,
            falling: previous & !self.down,
            hold,
            combo: if self.down.count_ones() >= 2 {
                self.down
            } else {
                0
            },
        }
    }
}

#[cfg(test)]
mod event_tests {
    use super::*;

    #[test]
    fn independent_debounce_and_high_bit_chords() {
        let mut panel = Panel180::new();
        let mut scan = |bits: u32, t| {
            panel.scan(
                (!bits).to_le_bytes(),
                bits & (1 << 24) == 0,
                bits & (1 << 25) == 0,
                t,
            )
        };
        let ab = (1 << 24) | (1 << 25);
        assert_eq!(scan(ab, 0).down, 0);
        assert_eq!(scan(ab | 1, 4).down, 0);
        let e = scan(ab, 8);
        assert_eq!((e.rising, e.combo), (ab, ab));
        assert_eq!(scan(ab, 507).hold, 0);
        assert_eq!(scan(ab, 508).hold, ab);
        assert_eq!(scan(ab, 509).hold, 0);
        assert_eq!(scan(1 << 25, 510).falling, 0);
        let e = scan(1 << 25, 518);
        assert_eq!((e.falling, e.combo, e.down), (1 << 24, 0, 1 << 25));
    }

    #[test]
    fn rollover_and_resumed_state_preserve_hold() {
        let mut panel = Panel180::new();
        panel.scan([0xff; 4], true, false, u32::MAX - 6);
        let e = panel.scan([0xff; 4], true, false, 1);
        assert_eq!(e.rising, 1 << 25);
        let mut snapshot = panel;
        for t in [400, 501, 502] {
            let e = panel.scan([0xff; 4], true, false, t);
            assert_eq!(e, snapshot.scan([0xff; 4], true, false, t));
            assert_eq!(e.rising, 0);
            assert_eq!(e.hold, if t == 501 { 1 << 25 } else { 0 });
        }
    }
}
