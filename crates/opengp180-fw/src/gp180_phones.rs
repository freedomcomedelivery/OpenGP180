// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 PHONES jack. 1.1.1: 0xcfc8 powers up with SW high and TRS low.
//! The detector at 0xccf0 runs on PIT0 (0x18178, 0x232bc) every 10 ms.
//! Only the jack switches are controlled here, not the TRRS mic or BT audio.

#[cfg(target_os = "none")]
use crate::gp180_board::{get, gpio, level};

const SWITCH: u8 = 2;
const TRS: u8 = 4;

#[derive(Default)]
struct Jack {
    last: u32,
    ticks: u8,
    detect: bool,
    mode_trs: bool,
    trs: bool,
}

impl Jack {
    fn status(&self) -> u8 {
        self.detect as u8 | ((self.ticks < 40) as u8 * SWITCH) | (self.trs as u8 * TRS)
    }

    fn update(&mut self, ms: u32, detect: bool, trrs: bool) -> u8 {
        if ms.wrapping_sub(self.last) < 10 {
            return self.status();
        }
        self.last = ms;
        self.detect = detect;
        if !detect {
            // The stock disconnect path opens SW immediately and leaves the
            // mode switch latched until the next insertion (0xce02).
            self.ticks = 0;
        } else if self.mode_trs == trrs {
            self.mode_trs = !trrs;
            self.ticks = 0;
            if trrs {
                self.trs = false;
            }
        } else {
            self.ticks = self.ticks.saturating_add(1);
            // The 40th sample also counts as the first of 190 settling
            // samples before the TRS selection is applied (0xcd72).
            if self.ticks == 40 + 190 - 1 {
                self.trs = self.mode_trs;
            }
        }
        self.status()
    }
}

#[cfg(target_os = "none")]
const GPIO1: usize = 0x401b8000;
#[cfg(target_os = "none")]
const GPIO2: usize = 0x401bc000;
#[cfg(target_os = "none")]
static mut JACK: Jack = Jack {
    last: 0,
    ticks: 0,
    detect: false,
    mode_trs: false,
    trs: false,
};

/// # Safety
/// Requires GPIO clocks and exclusive access to the PHONES pins and JACK.
#[cfg(target_os = "none")]
pub unsafe fn init() {
    unsafe {
        gpio(GPIO1, 27, 0x128, 0x1b0b0, Some(true));
        gpio(GPIO2, 5, 0x150, 0x1b0b0, Some(false));
        gpio(GPIO1, 22, 0x114, 0x1b0b0, None);
        JACK = Jack::default();
    }
}

/// Return sampled detect (bit 0), switch high (bit 1), TRS high (bit 2).
///
/// # Safety
/// Call only from the main loop after init(), with exclusive access to JACK.
#[cfg(target_os = "none")]
#[inline(never)]
pub unsafe fn poll(ms: u32, trrs: bool) -> u8 {
    unsafe {
        let jack = &mut *core::ptr::addr_of_mut!(JACK);
        let old = jack.status();
        let status = jack.update(ms, get(GPIO1 + 8) & (1 << 22) != 0, trrs);
        if (old ^ status) & SWITCH != 0 {
            level(GPIO1, 27, status & SWITCH != 0);
        }
        if (old ^ status) & TRS != 0 {
            level(GPIO2, 5, status & TRS != 0);
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_mode_change_and_unplug() {
        let mut jack = Jack::default();
        assert_eq!(jack.status(), 2);
        for tick in 1..=230 {
            let expected = match tick {
                1..=40 => 3,
                41..=229 => 1,
                _ => 5,
            };
            assert_eq!(jack.update(tick * 10, true, false), expected);
            assert_eq!(jack.update(tick * 10 + 9, false, true), expected);
        }
        assert_eq!(jack.update(2310, false, false), 6);
        assert_eq!(jack.update(2320, true, true), 3);
        for tick in 1..=230 {
            assert_eq!(
                jack.update(2320 + tick * 10, true, true),
                if tick < 40 { 3 } else { 1 }
            );
        }
        assert_eq!(jack.update(4630, true, false), 3);
        assert_eq!(jack.update(4640, false, false), 2);
    }

    #[test]
    fn bounce_and_counter_wrap() {
        let mut jack = Jack::default();
        let start = u32::MAX - 17;
        assert_eq!(jack.update(start, true, true), 3);
        assert_eq!(jack.update(start + 10, true, true), 3);
        assert_eq!(jack.update(0, false, true), 3);
        assert_eq!(jack.update(2, false, true), 2);
        for tick in 1..=39 {
            assert_eq!(jack.update(2 + 10 * tick, true, true), 3);
        }
        assert_eq!(jack.update(402, false, true), 2);
        assert_eq!(jack.update(412, true, true), 3);
    }
}
