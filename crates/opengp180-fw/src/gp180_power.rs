// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 CPU clock selection and USB charging.
//!
//! Keep the loader's PLLs and core voltage. Select between the two already
//! running clocks, using PERIPH_CLK2 for the intermediate handover. The CPU
//! and IPG move together, leaving SAI, USB, NOR, LPSPI, LPUART and SDRAM
//! on their own roots. Never change clocks if SEMC follows PERIPH_CLK.

const STOCK: u16 = 600;
const ECO: u16 = 528;
const PERIPH_CLK2: u32 = 1 << 25;
const PRE_PERIPH: u32 = 3 << 18;
const ECO_BUDGET: u32 = ECO as u32 * 1_000_000 / 750;
const UP_THRESHOLD: u32 = ECO_BUDGET * 65 / 100;

// The GP-150 also has an OTG source mode. The GP-180 may already be attached
// to a powered USB host. Fail closed even on legacy or malformed settings.
fn charge_mode(request: u8) -> u8 {
    if request == 0 { 0 } else { 1 }
}

#[derive(Default)]
struct Governor {
    quiet_ms: u32,
}

impl Governor {
    fn target(&mut self, mode: u8, current: u16, peak: u32, elapsed: u32) -> u16 {
        if mode != 0 {
            self.quiet_ms = 0;
            return if mode == 1 { ECO } else { STOCK };
        }
        // OpenGP150 AUTO thresholds. Compare against projected *lower*
        // budget on the way down. Never downshift on a stopped DMA stream.
        if peak == 0 || peak > UP_THRESHOLD {
            self.quiet_ms = 0;
            return STOCK;
        }
        if current == STOCK && peak < ECO_BUDGET * 42 / 100 {
            self.quiet_ms += elapsed.min(20);
            if self.quiet_ms >= 4000 {
                self.quiet_ms = 0;
                return ECO;
            }
        } else {
            self.quiet_ms = 0;
        }
        current
    }
}

#[derive(Clone, Copy)]
struct Tree {
    cbcdr: u32,
    cbcmr: u32,
    cacrr: u32,
    arm: u32,
    sys: u32,
    usb: u32,
    ccsr: u32,
    sys_num: u32,
}

impl Tree {
    // Full-speed IPG must be /4. Reject unlocked, bypassed, powered-down
    // or unexpected PLLs instead of reprogramming a clock another client uses.
    fn errors(&self, current: u16) -> u8 {
        let mux = if current == STOCK { PRE_PERIPH } else { 0 };
        u8::from(self.cbcdr & (1 << 6) == 0)
            | (u8::from(self.cbcdr & (PERIPH_CLK2 | 0x1f00) != 3 << 8) << 1)
            | (u8::from(self.cbcmr & PRE_PERIPH != mux) << 2)
            | (u8::from(self.arm & 0x8001_307f != 0x8000_2064 || self.cacrr & 7 != 1) << 3)
            | (u8::from(self.sys & 0x8001_3001 != 0x8000_2001 || self.sys_num != 0) << 4)
            | (u8::from(self.usb & 0x8001_3002 != 0x8000_3000 || self.ccsr & 1 != 0) << 5)
    }
}

#[cfg(target_os = "none")]
pub use board::{Power, uart5_irq};

#[cfg(target_os = "none")]
mod board {
    use super::*;
    use crate::{
        clocks, controls_uart as uart, gp180_audio as audio,
        gp180_board::{get, gpio, mask, put},
        hal::{CCM_ANALOG_BASE as ANALOG, CCM_BASE as CCM, IOMUXC_BASE as MUX, dsb, isb},
    };

    const CBCDR: usize = CCM + 0x14;
    const CBCMR: usize = CCM + 0x18;
    const CDHIPR: usize = CCM + 0x48;

    fn tree() -> Tree {
        unsafe {
            Tree {
                cbcdr: get(CBCDR),
                cbcmr: get(CBCMR),
                cacrr: get(CCM + 0x10),
                arm: get(ANALOG),
                sys: get(ANALOG + 0x30),
                usb: get(ANALOG + 0x10),
                ccsr: get(CCM + 0x0c),
                sys_num: get(ANALOG + 0x50),
            }
        }
    }

    #[inline(always)]
    unsafe fn settled() -> bool {
        unsafe {
            dsb();
            for _ in 0..256 {
                if get(CDHIPR) & 0x1002b == 0 {
                    return true;
                }
            }
        }
        false
    }

    // No SDRAM calls, unbounded waits, PLL writes or voltage changes in the
    // masked interval. PERIPH_CLK2 /1 = 480 MHz during the mux transition.
    #[unsafe(link_section = ".text.itcm")]
    #[inline(never)]
    unsafe fn select(t: Tree, target: u16) -> bool {
        const ALT: u32 = 3 << 12;
        const DIV: u32 = 7 << 27;
        let next = (t.cbcmr & !PRE_PERIPH) | if target == STOCK { PRE_PERIPH } else { 0 };
        unsafe {
            if !settled() {
                return false;
            }
            put(CBCMR, t.cbcmr & !ALT);
            put(CBCDR, t.cbcdr & !DIV);
            if !settled() || get(CBCMR) & ALT != 0 || get(CBCDR) & DIV != 0 {
                return false;
            }
            put(CBCDR, (t.cbcdr & !DIV) | PERIPH_CLK2);
            if !settled() || get(CBCDR) & PERIPH_CLK2 == 0 {
                return false;
            }
            put(CBCMR, next & !ALT);
            dsb();
            put(CBCDR, t.cbcdr & !DIV);
            if !settled() || get(CBCDR) & PERIPH_CLK2 != 0 {
                return false;
            }
            // Restore the loader's inactive alternate clock settings only.
            mask(CBCMR, ALT, t.cbcmr & ALT);
            put(CBCDR, t.cbcdr);
            let ok = settled() && get(CBCMR) == next && get(CBCDR) == t.cbcdr;
            isb();
            ok
        }
    }

    #[unsafe(link_section = ".text.itcm_irq")]
    pub unsafe extern "C" fn uart5_irq() {
        unsafe { uart::handle_lpuart5_irq() }
    }

    unsafe fn init_pmu() -> bool {
        unsafe {
            // GP-180 1.1.1 at 0x30716, 0x307a2, 0xd014: GPIO2[27] low
            // for both sink modes. Never assert the external 5V boost.
            gpio(0x401b_c000, 27, 0x1a8, 0x1b0b0, Some(false));
            // 0x5324 pin table. B1_12 TX, B1_13 RX. Keep B1_14/15 (ENC4).
            mask(CCM + 0x74, 0, 3 << 2); // CCGR3.CG1
            dsb();
            for (pad, daisy) in [(0x1ac, 0x54c), (0x1b0, 0x548)] {
                put(MUX + pad + 0x1f0, 0x1b0b0);
                put(MUX + daisy, 1);
                put(MUX + pad, 0x11);
            }
            // 0x1e1b6, 0x1e1e4: UART index 4, 115200 baud, IRQ24.
            uart::init_pmu_uart()
        }
    }

    pub struct Power {
        gov: Governor,
        errors: u8,
        pmu_ready: bool,
        last_ms: u32,
        mode: u8,
        charge: u8,
        steps: u16,
    }

    impl Power {
        /// Call once with pin clocks, PLL3 and vector 40 already configured.
        pub unsafe fn new() -> Self {
            clocks::set_display_budget_for_mode(2, STOCK);
            Self {
                gov: Governor::default(),
                errors: tree().errors(STOCK),
                pmu_ready: unsafe { init_pmu() },
                last_ms: 0,
                mode: 0xff,
                charge: 0xff,
                steps: 0,
            }
        }

        /// Foreground only, with IRQs enabled. Returns true on a clock step.
        pub unsafe fn poll(&mut self, ms: u32, mode: u8, charge: u8) -> bool {
            let elapsed = ms.wrapping_sub(self.last_ms);
            if self.pmu_ready && elapsed >= 10 {
                // 0x30862 / 0x3087c: 81 00 then 82 01 (Charge) or 82 00
                // (No Power). Use the original Ch641 queue and ACK parser.
                self.charge = charge_mode(charge);
                unsafe {
                    uart::set_usb_charge_mode(self.charge);
                    uart::pmu_service_10ms(ms);
                }
            }
            let changed = mode != self.mode;
            // A spike on ECO has less than six blocks (8 ms) before
            // the audio guard can mute a heavy preset. Do not wait for
            // the 10 ms periodic tick, or defer the next PMU tick.
            let urgent = mode == 0
                && clocks::current_cpu_mhz() == ECO
                && audio::window_peak() > UP_THRESHOLD;
            if elapsed < 10 && !changed && !urgent {
                return false;
            }
            self.mode = mode;
            if elapsed >= 10 {
                self.last_ms = ms;
            }
            if changed {
                clocks::set_display_budget_for_mode(if self.errors == 0 { mode } else { 2 }, STOCK);
            }
            let peak = audio::take_window_peak();
            if self.errors != 0 || peak == 0 {
                self.gov.quiet_ms = 0;
                return false;
            }
            let current = clocks::current_cpu_mhz();
            let target = self.gov.target(mode, current, peak, elapsed);
            if target == current {
                return false;
            }
            let t = tree();
            self.errors = t.errors(current);
            if self.errors != 0 {
                return false;
            }
            unsafe {
                core::arch::asm!("cpsid i", options(nostack, preserves_flags));
                let ok = select(t, target);
                // On a handshake failure stop switching and report the
                // observed source, including a stranded intermediate clock.
                let actual = if get(CBCDR) & PERIPH_CLK2 != 0 {
                    480
                } else if get(CBCMR) & PRE_PERIPH == 0 {
                    ECO
                } else {
                    STOCK
                };
                if actual != current {
                    let hz = u32::from(actual) * 1_000_000;
                    clocks::publish_clock_step(hz, hz / 4);
                    self.steps = self.steps.wrapping_add(1);
                }
                if !ok || actual != target {
                    self.errors |= 0x80;
                }
                core::arch::asm!("cpsie i", options(nostack, preserves_flags));
                actual != current
            }
        }

        pub fn status(&self) -> [u32; 8] {
            let t = tree();
            let d = uart::pmu_ext_diag();
            [
                clocks::current_cpu_mhz().into(),
                self.errors as u32 | (self.mode as u32) << 8 | (self.steps as u32) << 16,
                t.cbcdr,
                t.cbcmr,
                t.arm,
                d.tx_count as u32 | (d.ack_count as u32) << 16,
                u32::from_le_bytes([
                    d.status,
                    self.charge,
                    d.flags,
                    self.pmu_ready as u8 | (uart::pmu_status_seen() as u8) << 1,
                ]),
                t.sys,
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengp150_core::pmu::{PmuQueue, encode_pmu_cmd};

    const LOADER: Tree = Tree {
        cbcdr: (3 << 8) | (1 << 6),
        cbcmr: PRE_PERIPH | (3 << 26) | (2 << 4),
        cacrr: 1,
        arm: 0x8000_2064,
        sys: 0x8000_2001,
        usb: 0x8000_3040,
        ccsr: 0,
        sys_num: 0,
    };

    #[test]
    fn require_static_sdram_clock_and_locked_sources() {
        assert_eq!(LOADER.errors(STOCK), 0);
        assert_eq!(
            Tree {
                cbcmr: LOADER.cbcmr & !PRE_PERIPH,
                ..LOADER
            }
            .errors(ECO),
            0
        );
        for tree in [
            Tree {
                cbcdr: LOADER.cbcdr & !(1 << 6),
                ..LOADER
            },
            Tree {
                cbcdr: LOADER.cbcdr | PERIPH_CLK2,
                ..LOADER
            },
            Tree {
                cbcdr: LOADER.cbcdr & !(1 << 8),
                ..LOADER
            },
            Tree { cacrr: 0, ..LOADER },
            Tree {
                arm: LOADER.arm | 0x1_0000,
                ..LOADER
            },
            Tree {
                sys: LOADER.sys & !1,
                ..LOADER
            },
            Tree {
                sys_num: 1,
                ..LOADER
            },
            Tree {
                usb: LOADER.usb & !(1 << 31),
                ..LOADER
            },
            Tree { ccsr: 1, ..LOADER },
        ] {
            assert_ne!(tree.errors(STOCK), 0);
        }
    }

    #[test]
    fn auto_uses_peaks_and_hysteresis_and_bounds_imported_modes() {
        let mut g = Governor::default();
        let quiet = ECO_BUDGET / 4;
        assert_eq!(ECO_BUDGET, 704_000);
        for _ in 0..399 {
            assert_eq!(g.target(0, STOCK, quiet, 10), STOCK);
        }
        assert_eq!(g.target(0, STOCK, quiet, 10), ECO);
        assert_eq!(g.target(0, ECO, ECO_BUDGET / 2, 10), ECO);
        assert_eq!(g.target(0, ECO, ECO_BUDGET * 66 / 100, 10), STOCK);
        assert_eq!(g.target(0, STOCK, quiet, 5000), STOCK);
        assert_eq!(g.target(1, STOCK, quiet, 10), ECO);
        for mode in 2..=255 {
            assert_eq!(g.target(mode, ECO, quiet, 10), STOCK);
        }
    }

    #[test]
    fn sink_only_sequences_through_shared_pmu() {
        // Capture of GP-180 v1.1.1 queue entries at 0x2026b728 while
        // emulating 0x30828 (both modes) and 0x11264 (status query).
        // Independent of the shared encoder under test.
        const SINK: &[u8] = &[0x60, 0x81, 0x01, 0x1f, 0x00];
        const CHARGE: &[u8] = &[0x62, 0x82, 0x01, 0x1f, 0x01];
        const NO_POWER: &[u8] = &[0x63, 0x82, 0x01, 0x1f, 0x00];
        const STATUS: &[u8] = &[0xef, 0x0f, 0x00, 0x1f];
        for raw in 0..=255 {
            let mode = charge_mode(raw);
            assert!(mode <= 1);
            let mut q = PmuQueue::new();
            q.set_usb_mode(mode);
            let enabled = u8::from(raw == 0);
            let mut wire = [0; 8];
            for (ms, expected, arg) in [
                (10, SINK, 0),
                (20, if raw == 0 { CHARGE } else { NO_POWER }, enabled),
                (30, STATUS, 1 | enabled << 1),
            ] {
                let len = q.tick_10ms(ms, &mut wire);
                assert_eq!(&wire[..len], expected);
                // Simulate the stock lower 7-bit response opcode.
                let mut frame = [0; 8];
                let n = encode_pmu_cmd(expected[1] & 0x7f, &[arg], &mut frame);
                for &b in &frame[..n] {
                    q.feed_rx_byte(b);
                }
            }
            assert_eq!(q.ack_count, 3);
            assert!(q.is_mode_acked() && q.status_seen && !q.reverse_pwr);
            assert_eq!(q.usb_chg_en, enabled == 1);
        }
    }
}
