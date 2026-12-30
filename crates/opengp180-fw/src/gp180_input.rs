// SPDX-License-Identifier: GPL-3.0-only
//! GP-180's physical MASTER knob, left of the LCD. The INPUT trim in GLOBAL
//! is a separate digital gain. Stock 1.1.1: ADC1_IN12 in trigger 0 slot 0,
//! event (4, 0) at 0x33f80 -> 0x2a3ec -> 0xcc20 (normalized master level).
//! Stock EXP/MIDI IN is ADC1_IN8, trigger 0 slot 2. The 0x23200 scan posts
//! (4, 2), dispatched at 0x33f88 to 0x2a3a0 only for jack 1 in EXP mode.
//! Jack 2 is digital FS/MIDI OUT. No internal pedal or toe switch.
//! Interleave software-triggered conversions without PIT, ADC_ETC or IRQs.

use opengp150_core::fw_node::FwNode;

#[cfg(target_os = "none")]
use crate::{
    controls_uart::ADC1_BASE as ADC,
    gp180_board::{get, mask, put},
};

// Stock 1.1.1 uses trigger 0 slot 6 for the battery divider (0x4904).
// Keep the completed channel with the conversion. A jack mode change must
// never turn a late expression or cell voltage reading into a volume change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum Channel {
    #[default]
    Volume = 12,
    Expression = 8,
    Battery = 14,
}

#[derive(Default)]
pub struct Master {
    filtered: u16,
    anchor: u16,
    level: Option<u8>,
    exp: Option<u16>,
    exp_enabled: bool,
    channel: Channel,
    last_cell_ms: u32,
    pub cell: Option<u16>,
    #[cfg(target_os = "none")]
    last_ms: u32,
    #[cfg(target_os = "none")]
    calibrated: bool,
}

impl Master {
    // 1.1.1 quantizes to raw >> 4, divides by 255, then zeros levels
    // below 0.005 at 0xcc20. Both codes 0 and 1 are inside the mute range.
    const MUTE_MAX: u16 = 31;

    fn percent(raw: u16) -> u8 {
        if raw <= Self::MUTE_MAX {
            0
        } else {
            ((u32::from(raw) * 100 + 2047) / 4095) as u8
        }
    }

    /// # Safety
    /// Requires GP-180 pin setup and exclusive ownership of ADC1.
    #[cfg(target_os = "none")]
    pub unsafe fn init() -> Self {
        unsafe {
            mask(0x400f_c06c, 0, 3 << 16); // CCGR1 CG8
            core::arch::asm!("dsb sy");
            mask(0x401b_8004, 1 << 23, 0); // GPIO1[23] input
            put(0x401f_8308, 0); // GPIO_AD_B1_07, no pulls
            put(0x401f_8118, 0x15);
            mask(0x401b_8004, 1 << 19, 0); // GPIO1[19] input
            put(0x401f_82f8, 0); // GPIO_AD_B1_03, no pulls
            put(0x401f_8108, 0x15);
            mask(0x401b_8004, 1 << 25, 0); // GPIO_AD_B1_09, ADC1_IN14
            put(0x401f_8310, 0); // analog input, no pull
            put(0x401f_8120, 0x15);
            put(ADC, 31); // Stop any previous HC0 conversion.
            put(ADC + 0x44, 0xe338 & !(1 << 13)); // Stock CFG, software trigger.
            put(ADC + 0x4c, 2); // Clear CALF (W1C).
            put(ADC + 0x48, 0x21 | 0x80); // Average 32, start calibration.
        }
        Self::default()
    }

    /// Advance calibration and single-shot conversions without waiting.
    /// If the ADC stalls or calibration fails, digital controls remain usable.
    ///
    /// # Safety
    /// Requires init() and continued exclusive ownership of ADC1.
    #[cfg(target_os = "none")]
    #[inline(never)]
    pub unsafe fn poll(&mut self, ms: u32, volume: &mut u8) -> bool {
        if ms == self.last_ms {
            return false;
        }
        self.last_ms = ms;
        unsafe {
            if get(ADC + 0x20) & 1 == 0 {
                return false;
            }
            if !self.calibrated && (get(ADC + 0x48) & 0x80 != 0 || get(ADC + 0x4c) & 2 != 0) {
                return false;
            }
            let sample = (get(ADC + 0x24) & 0xfff) as u16;
            if !self.calibrated {
                self.calibrated = true; // Discard calibration conversion.
                put(ADC, Channel::Volume as u32);
                return false;
            }
            let completed = self.channel;
            self.channel = self.next_channel(ms);
            put(ADC, self.channel as u32);
            self.accept(completed, sample, volume)
        }
    }

    fn next_channel(&mut self, ms: u32) -> Channel {
        if self.channel == Channel::Volume && self.exp_enabled {
            Channel::Expression
        } else if self.channel != Channel::Battery && ms.wrapping_sub(self.last_cell_ms) >= 20 {
            self.last_cell_ms = ms;
            Channel::Battery
        } else {
            Channel::Volume
        }
    }

    fn accept(&mut self, channel: Channel, sample: u16, volume: &mut u8) -> bool {
        match channel {
            Channel::Volume => return self.update(sample, volume),
            Channel::Expression => self.filter_exp(sample),
            Channel::Battery => self.cell = Some(sample),
        }
        false
    }

    fn filter_exp(&mut self, raw: u16) {
        // Seed on first conversion, then use the OpenGP150 3:1 low-pass.
        // A conversion started before a switch to MIDI can still finish.
        if self.exp_enabled {
            let last = self.exp.unwrap_or(raw);
            self.exp = Some((3 * last + raw + 2) / 4);
        }
    }

    /// Called once after poll(). The MIDI receiver owns the jack mux.
    /// The node uses 0xffff to distinguish an unavailable pedal from heel.
    pub fn expression(&mut self, node: &mut FwNode) {
        self.exp_enabled = node.global.ext_jack_mode == 1;
        if !self.exp_enabled {
            self.exp = None;
        }
        let raw = self.exp.unwrap_or(u16::MAX);
        if raw.abs_diff(node.exp2_raw) >= 2 {
            node.exp2_raw = raw;
        }
    }

    fn update(&mut self, raw: u16, volume: &mut u8) -> bool {
        // At boot the knob may lower the restored value, never raise it.
        // Later CC7/encoder edits re-anchor the knob even at its minimum.
        if self.level != Some(*volume) {
            let previous = *volume;
            if self.level.is_none() {
                *volume = previous.min(Self::percent(raw));
            }
            self.filtered = raw;
            self.anchor = raw;
            self.level = Some(*volume);
            return *volume != previous;
        }
        // Detect entry into the physical stop before applying the deadband.
        // A slow descent can leave fewer than 16 counts between 1% and mute.
        if raw <= Self::MUTE_MAX && self.anchor > Self::MUTE_MAX {
            self.filtered = raw;
            self.anchor = raw;
            self.level = Some(0);
            let changed = *volume != 0;
            *volume = 0;
            return changed;
        }
        self.filtered = (3 * self.filtered + raw + 2) / 4;
        let delta = self.filtered.abs_diff(self.anchor);
        let full = self.filtered >= 4079 && *volume != 100;
        if delta < 48 && !(full && delta >= 16) {
            return false;
        }
        let level = Self::percent(self.filtered);
        // A high knob at power-on must not turn the output up when the
        // first movement is downward toward the saved value.
        let downward = self.filtered < self.anchor;
        self.anchor = self.filtered;
        if downward && level > *volume {
            return false;
        }
        *volume = level;
        self.level = Some(*volume);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_sampling_isolated_from_both_controls_and_clock_wrap() {
        let mut m = Master::default();
        m.last_cell_ms = u32::MAX - 12;
        let mut vol = 35;
        for step in 0..220u32 {
            m.exp_enabled = step % 7 != 0;
            let now = (u32::MAX - 10).wrapping_add(step);
            let completed = m.channel;
            m.channel = m.next_channel(now);
            let value = match completed {
                Channel::Volume => 1460,
                Channel::Expression => 385,
                Channel::Battery => 2512,
            };
            assert!(!m.accept(completed, value, &mut vol));
            assert_eq!(vol, 35);
            assert!(m.exp.is_none_or(|raw| raw == 385));
            assert_eq!(
                m.cell.take(),
                (completed == Channel::Battery).then_some(2512)
            );
            if completed == Channel::Battery {
                assert_eq!(m.channel, Channel::Volume);
            }
        }
        assert!(m.last_cell_ms > 170);
    }

    #[test]
    fn expression_filter_starts_at_the_input_and_ignores_in_flight_midi_samples() {
        let mut m = Master::default();
        m.filter_exp(3000);
        assert_eq!(m.exp, None);
        m.exp_enabled = true;
        m.filter_exp(3000);
        assert_eq!(m.exp, Some(3000));
        m.filter_exp(1000);
        assert_eq!(m.exp, Some(2500));
        for _ in 0..48 {
            m.filter_exp(0);
        }
        assert!(m.exp.unwrap() <= 2);
        assert_eq!(m.level, None);
    }

    #[test]
    fn master_preserves_digital_control_and_ignores_noise() {
        let mut m = Master::default();
        let mut vol = 35;
        for digital in [35, 73, 0, 100] {
            vol = digital;
            for raw in [3050, 3053, 3040, 3060, 3054].into_iter().cycle().take(100) {
                assert!(!m.update(raw, &mut vol));
                assert_eq!(vol, digital);
            }
        }
        assert!(m.update(2030, &mut vol));
        assert!(vol < 100);
    }

    #[test]
    fn master_sweeps_both_ways_and_reaches_mute() {
        let mut m = Master::default();
        let mut vol = 35;
        assert!(!m.update(1430, &mut vol));
        for (raw, expected) in [(4095, 100), (2048, 50), (0, 0), (4095, 100)] {
            let mut moved = false;
            for _ in 0..64 {
                let prev = vol;
                moved |= m.update(raw, &mut vol);
                assert!(vol <= 100);
                assert!(if prev <= expected {
                    vol >= prev
                } else {
                    vol <= prev
                });
            }
            assert!(moved);
            assert!(vol.abs_diff(expected) <= u8::from(expected == 50));
        }
    }

    #[test]
    fn boot_takes_the_lower_of_knob_and_saved_volume() {
        for (raw, saved, expected) in [
            (0, 80, 0),
            (31, 100, 0),
            (32, 100, 1),
            (1024, 80, 25),
            (2048, 35, 35),
            (4095, 35, 35),
            (4095, 0, 0),
        ] {
            let mut m = Master::default();
            let mut volume = saved;
            assert_eq!(m.update(raw, &mut volume), saved != expected);
            assert_eq!(volume, expected);
            for _ in 0..64 {
                assert!(!m.update(raw, &mut volume));
                assert_eq!(volume, expected);
            }
        }
    }

    #[test]
    fn slow_descent_cannot_raise_level_or_skip_mute() {
        let mut m = Master::default();
        let mut volume = 35;
        for raw in (31..=4095).rev() {
            let before = volume;
            m.update(raw, &mut volume);
            assert!(volume <= before);
        }
        assert_eq!(volume, 0);
        // Even one ADC count across the boundary must reach mute.
        let mut m = Master::default();
        volume = 1;
        m.update(32, &mut volume);
        assert!(m.update(31, &mut volume));
        assert_eq!(volume, 0);
    }

    #[test]
    fn cc7_at_the_stop_holds_until_motion() {
        let mut m = Master::default();
        let mut volume = 45;
        assert!(m.update(0, &mut volume));
        for value in [83, 35, 0, 42] {
            volume = value;
            for raw in [0, 3, 31, 12, 1].into_iter().cycle().take(64) {
                assert!(!m.update(raw, &mut volume));
                assert_eq!(volume, value);
            }
        }
        assert!(m.update(2048, &mut volume));
        assert!(m.update(31, &mut volume));
        assert_eq!(volume, 0);
    }
}
