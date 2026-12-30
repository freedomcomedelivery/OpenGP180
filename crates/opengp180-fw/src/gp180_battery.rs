// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 uses the GP-150 battery divider and CH641 charger signals.
//! Sampling shares the foreground's ADC1 sequencer with MASTER and EXP.
//! This monitor never programs the charger or changes power policy.

#[cfg(target_os = "none")]
use crate::{controls_uart as uart, gp180_engine as engine};
use opengp150_core::pmu::BatterySocTracker;

#[derive(Default)]
pub struct Battery {
    soc: BatterySocTracker,
    sampled_at: Option<u32>,
    updated_at: u32,
    #[cfg(target_os = "none")]
    filter: Option<uart::BatAdcTrimFilter>,
}

impl Battery {
    pub fn clock_step(&mut self) {
        self.soc.notify_clock_step();
    }

    // An open input, a saturated ADC or stalled conversions are not 0% or 100%.
    fn accept(&mut self, now: u32, mv: u16) -> bool {
        if !(2500..=4450).contains(&mv) {
            return false;
        }
        self.sampled_at = Some(now);
        true
    }

    fn expired(&self, now: u32) -> bool {
        self.sampled_at.is_some_and(|t| now.wrapping_sub(t) >= 1000)
    }

    fn update(&mut self, now: u32, mv: u16, status_seen: bool, flags: u8) {
        let dt = now.wrapping_sub(self.updated_at).min(250);
        self.updated_at = now;
        // Same inputs as OpenGP150. USB power and charge enable alone do
        // not mean the cell is charging. Bit 6 is the physical GPIO1[11].
        self.soc.update(
            mv,
            None,
            status_seen,
            flags & 1 != 0,
            flags & 8 != 0,
            flags & 16 != 0,
            flags & 4 != 0,
            flags & 64 != 0,
            dt,
            now,
        );
    }

    #[cfg(target_os = "none")]
    pub fn poll(&mut self, now: u32, sample: Option<u16>) {
        if self.expired(now) {
            *self = Self::default();
            engine::brief(|n| {
                n.battery_pct = 255;
                n.battery_charging = false;
                n.bat_adc_raw = 0;
                n.bat_mv = 0;
                n.pmu_chg_state = self.soc.chg_state as u8;
                n.pmu_raw_soc = 255;
                n.pmu_ocv_mv = 0;
                n.pmu_filt_mv = 0;
            });
        }
        let Some(raw) = sample else { return };
        // Stock 1.1.1, 0x4904: ADC1_IN14, 3.3 V reference, 1.96 divider.
        if !self.accept(now, uart::battery_mv_from_adc(raw)) {
            return;
        }
        let filtered = match &mut self.filter {
            Some(filter) => filter.push(raw),
            None => {
                self.filter = Some(uart::BatAdcTrimFilter::new(raw));
                self.updated_at = now;
                return;
            }
        };
        if now.wrapping_sub(self.updated_at) < 100 {
            return;
        }
        let mv = uart::battery_mv_from_adc(filtered);
        let d = uart::pmu_ext_diag();
        self.update(now, mv, uart::pmu_status_seen(), d.flags);
        let filt_mv = self.soc.filt_mv_u16();
        let charging = self.soc.is_actively_charging();
        // Keep sorting, floating-point work and PMU reads outside the guard.
        engine::brief(|n| {
            n.battery_pct = self.soc.display_pct;
            n.battery_charging = charging;
            n.bat_adc_raw = filtered;
            n.bat_mv = mv;
            n.pmu_raw = d.raw_rx;
            n.pmu_raw_len = d.raw_len;
            n.pmu_status = d.status;
            n.pmu_flags = d.flags;
            n.pmu_aux = d.aux_u16;
            n.pmu_tx = d.tx_count;
            n.pmu_ack = d.ack_count;
            n.pmu_chg_state = self.soc.chg_state as u8;
            n.pmu_raw_soc = self.soc.raw_soc_pct;
            n.pmu_ocv_mv = self.soc.last_ocv_mv;
            n.pmu_filt_mv = filt_mv;
            n.pmu_chg_ma = opengp150_core::pmu::CHG_MA_UNAVAILABLE;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn boot(mv: u16, flags: u8) -> Battery {
        let mut b = Battery::default();
        for t in (100..=2000).step_by(100) {
            assert!(b.accept(t, mv));
            b.update(t, mv, true, flags);
            if t < 1500 {
                assert_eq!(b.soc.display_pct, 255);
            }
        }
        assert!(b.soc.display_pct <= 100);
        b
    }

    #[test]
    fn percentage_tracks_cell_voltage_after_settling() {
        let low = boot(3540, 0);
        let mid = boot(3820, 0);
        let high = boot(4140, 0);
        assert!(low.soc.display_pct < mid.soc.display_pct);
        assert!(mid.soc.display_pct < high.soc.display_pct);
        assert!(!mid.soc.is_actively_charging());
    }

    #[test]
    fn usb_or_charge_mode_alone_is_not_charging() {
        for flags in [1, 2, 3, 0x13, 0x40, 0x41, 0x57] {
            assert!(!boot(3830, flags).soc.is_actively_charging());
        }
        let mut b = boot(3880, 0x53);
        assert!(b.soc.is_actively_charging());
        assert!(b.soc.display_pct < 100);
        b.clock_step();
        for t in (2100..=3500).step_by(100) {
            b.update(t, 3830, true, 2);
        }
        assert!(!b.soc.is_actively_charging());
        assert!(boot(3870, 0x58).soc.is_actively_charging());
    }

    #[test]
    fn invalid_levels_do_not_keep_a_dead_channel_alive() {
        let mut b = Battery::default();
        assert!(!b.accept(0, 0));
        assert!(!b.accept(1, 6000));
        assert!(b.sampled_at.is_none());
        assert!(b.accept(u32::MAX - 500, 3980));
        assert!(!b.expired(498));
        assert!(!b.accept(499, 6000));
        assert!(b.expired(499));
    }
}
