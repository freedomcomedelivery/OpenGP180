// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 performance LCD. ST7789 command transport and synchronized dirty rectangles.
//! The GP-180 reset, D/C, panel geometry and gamma settings follow stock 1.1.1.
//! NXP MIMXRT1042 and MIMXRT1062 SDKs name the block at 0x403a0000
//! LPSPI3 and LPSPI4 respectively. The mux, gate and offsets agree.

#[cfg(not(test))]
use crate::gp180_board::delay_us;
#[cfg(not(test))]
use core::ptr::{read_volatile, write_volatile};
#[cfg(test)]
use mock::{delay_us, rd, rd16, wr, wr16};
use opengp150_core::device::io;
use opengp150_core::lcd_ui::rgb565;

const CCM: usize = 0x400f_c000;
const IOMUXC: usize = 0x401f_8000;
const GPIO2: usize = 0x401b_c000;
const PWM2: usize = 0x403e_0000;
const SPI: usize = 0x403a_0000;
const CR: usize = SPI + 0x10;
const SR: usize = SPI + 0x14;
const TCR: usize = SPI + 0x60;
const TDR: usize = SPI + 0x64;

const RESET: u32 = 1 << io::LCD_GPIO2[0];
const DC: u32 = 1 << io::LCD_GPIO2[1];
const WIDTH: u16 = io::LCD_SIZE[0];
const HEIGHT: u16 = io::LCD_SIZE[1];
// ST7789V §8.12, fig. 33. Keep the original MX mirror but clear MV.
// CASET=y, RASET=x, pixels in column-major UI order. The same logical
// pixel (x,y) still lands at physical (239-y,x) as with MADCTL=0x60.
const MADCTL: u8 = 0x40;
const RXMSK: u32 = 1 << 19;
const TDF: u32 = 1;
const TCF: u32 = 1 << 10;
const ERRORS: u32 = (1 << 11) | (1 << 12);
const BUSY: u32 = 1 << 24;

type Transfer = Result<(), ()>;

// The board loop owns these peripheral blocks exclusively.
// No ISR is installed by this module.
#[cfg(not(test))]
#[inline(always)]
fn rd(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[cfg(not(test))]
#[inline(always)]
fn wr(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

#[cfg(not(test))]
fn rd16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

#[cfg(not(test))]
fn wr16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}

fn pin(bit: u32, high: bool) {
    wr(GPIO2 + if high { 0x84 } else { 0x88 }, bit);
}

fn pad(mux: usize, mode: u32) {
    wr(IOMUXC + mux + 0x1f0, 0x1b0b0);
    wr(IOMUXC + mux, mode);
}

fn configure_spi() {
    let ccgr0 = CCM + 0x68;
    let ccgr1 = CCM + 0x6c;
    let ccgr4 = CCM + 0x78;
    wr(ccgr0, rd(ccgr0) | (3 << 30)); // GPIO2
    wr(ccgr4, rd(ccgr4) | (3 << 2) | (3 << 18)); // IOMUXC, PWM2

    // Decode clocks.rs POST_DCDC_CCM_STEPS using ccm_set_field:
    // 0x8000_fa18=3, 0x8000_6418=2 mean CBCMR /4 and PLL2 direct.
    // Only select this root when the inherited system PLL is running.
    // No PLL, voltage or CPU clock changes. Other SPI instances must be idle.
    let pll = rd(0x400d_8030);
    let divider = if pll & 0x8001_3000 == 0x8000_2000 {
        let gates = rd(ccgr1);
        wr(ccgr1, gates & !0xff);
        let cbcmr = CCM + 0x18;
        wr(cbcmr, (rd(cbcmr) & !0x1c00_0030) | (3 << 26) | (2 << 4));
        wr(ccgr1, gates | (3 << 6));
        9 // 528 MHz / 4 / (9+2) = 12 MHz
    } else {
        wr(ccgr1, rd(ccgr1) | (3 << 6));
        62 // Retain the inherited root and use a conservative /64.
    };
    pin(RESET, true);
    pin(DC, false);
    wr(GPIO2 + 4, rd(GPIO2 + 4) | RESET | DC);
    pad(0x140, 5); // GPIO_B0_01, D/C
    pad(0x158, 5); // GPIO_B0_07, reset
    wr(CR, 0x302); // reset peripheral and FIFOs
    delay_us(10);
    wr(CR, 0);
    wr(SPI + 0x18, 0); // IER
    wr(SPI + 0x1c, 0); // DER
    wr(SPI + 0x24, 1); // master, PCS0 active low
    wr(SPI + 0x40, 0x0404_0400 | divider);
    wr(SPI + 0x58, 1); // TDF must remain set with a lone TCR entry in the FIFO.
    wr(SR, 0x3f00);
    wr(CR, 1);
    for (mux, daisy) in [(0x13c, 0x51c), (0x144, 0x528), (0x148, 0x520)] {
        wr(IOMUXC + daisy, 0);
        pad(mux, 3); // GPIO_B0_00 PCS0, _02 SDO, _03 SCK
    }
}

pub fn brightness(value: u8) {
    let ctl = PWM2 + 0x188;
    wr16(ctl, (rd16(ctl) & !1) | 0x10);
    wr16(
        PWM2 + 0x16,
        (18750 * u32::from(value.clamp(10, 100)) / 100) as u16,
    );
    wr16(ctl, (rd16(ctl) & !0x10) | 0x101);
}

fn backlight() {
    // PWM2 SM0 A, as in lpspi::init_backlight_pwm and main.rs.
    // Duty 75%, 2 kHz if IPG=150 MHz. Keep unrelated channels and faults.
    let set = |off: usize, val: u16| wr16(PWM2 + off, val);
    let change = |off: usize, clear: u16, value: u16| {
        let old = rd16(PWM2 + off);
        set(off, (old & !clear) | value);
    };
    change(0x188, 0x101, 0x10); // stop SM0, CLDOK
    change(0x186, 0x0c, 0); // SM0SEL23
    change(0x2c, 0x0f, 0); // DISMAP0, channel A only
    change(0x22, 0x430, 0); // active high, PWMA
    set(0x04, 0xe000); // independent outputs, local init
    set(0x06, 0x420); // full cycle reload, /4
    set(0x02, 0);
    set(0x0a, 9375);
    set(0x0e, 18_749);
    set(0x12, 0);
    set(0x16, 14_062);
    change(0x182, 0x100, 0x1000); // unmask SM0 A
    change(0x180, 0, 0x100);
    change(0x188, 0x10, 0x101); // LDOK and RUN
    wr(IOMUXC + 0x478, 1);
    pad(0x154, 2); // GPIO_B0_06 PWM2_PWMA00
}

fn wait(drain: bool) -> Transfer {
    for _ in 0..50_000 {
        let sr = rd(SR);
        if sr & ERRORS != 0 {
            break;
        }
        if sr & TDF != 0 && (!drain || (sr & (TCF | BUSY) == TCF && rd(SPI + 0x5c) & 0x1f == 0)) {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(())
}

#[inline]
fn send(value: u16) -> Transfer {
    wait(false)?;
    wr(TDR, u32::from(value));
    Ok(())
}

fn finish() -> Transfer {
    // Drain the last shift-register word before changing D/C or frame size.
    wait(true)?;
    wr(SR, TCF);
    Ok(())
}

fn command(op: u8, data: &[u8]) -> Transfer {
    delay_us(1);
    pin(DC, false);
    delay_us(1);
    wr(TCR, RXMSK | 7);
    send(op.into())?;
    finish()?;
    if !data.is_empty() {
        delay_us(1);
        pin(DC, true);
        delay_us(1);
        for &byte in data {
            send(byte.into())?;
        }
        finish()?;
    }
    Ok(())
}

fn bounds(start: u16, length: u16, limit: u16) -> Result<[u8; 4], ()> {
    if length == 0 || length > limit || start > limit - length {
        return Err(());
    }
    let [a, b] = start.to_be_bytes();
    let [c, d] = (start + length - 1).to_be_bytes();
    Ok([a, b, c, d])
}

// Match OpenGP150's initial fill before DISPON. Keep the panel dark until
// every pixel of uninitialized GRAM is replaced. All UI goes through Surface.
fn clear_panel() -> Transfer {
    command(0x2a, &bounds(0, HEIGHT, HEIGHT)?)?;
    command(0x2b, &bounds(0, WIDTH, WIDTH)?)?;
    command(0x2c, &[])?;
    pin(DC, true);
    wr(TCR, RXMSK | 15);
    for _ in 0..u32::from(WIDTH) * u32::from(HEIGHT) {
        send(rgb565(11, 13, 16).swap_bytes())?;
    }
    finish()
}

fn start() -> Transfer {
    configure_spi();
    setup_te();
    delay_us(2_000);
    pin(RESET, false);
    delay_us(20_000);
    pin(RESET, true);
    delay_us(130_000);
    command(0x01, &[])?;
    delay_us(130_000);
    command(0x11, &[])?;
    delay_us(130_000);
    panel_settings()?;
    clear_panel()?;
    delay_us(20_000);
    command(0x29, &[])?;
    backlight();
    Ok(())
}

fn panel_settings() -> Transfer {
    const SETTINGS: &[(u8, &[u8])] = &[
        (0x38, &[]),
        (0x13, &[]),
        (0x21, &[]),
        (0x36, &[MADCTL]),
        (0x3a, &[0x55]),
        (0x51, &[0xff]),
        (0xb0, &[0, 0xf8]),
        (0xb2, &[12, 12, 0, 0x33, 0x33]),
        (0xb7, &[0x75]),
        (0xbb, &[0x1c]),
        (0xc0, &[0x2c]),
        (0xc2, &[1]),
        (0xc3, &[0x13]),
        (0xc4, &[0x20]),
        (0xc6, &[0x1f]),
        (0xd0, &[0xa4, 0xa1]),
        (0xd6, &[0xa1]),
        (
            0xe0,
            &[
                0xd0, 12, 0x12, 14, 13, 8, 0x36, 0x44, 0x4b, 0x39, 0x15, 0x15, 0x2c, 0x2f,
            ],
        ),
        (
            0xe1,
            &[
                0xd0, 9, 14, 8, 7, 0x14, 0x35, 0x43, 0x4b, 0x36, 0x12, 0x13, 0x29, 0x2d,
            ],
        ),
        (0xc6, &[0x1f]),
    ];
    for &(cmd, data) in SETTINGS {
        command(cmd, data)?;
    }
    addressing()
}

/// # Safety
/// GP-180 only. Requires working bus clocks, low-speed GPIO2 routing and
/// exclusive use of SPI, PWM2 SM0A and the display pins during early boot.
pub unsafe fn init() -> bool {
    start().is_ok()
}

// A host-only trace, with zero as the default for idle FIFOs and clocks.
// SR is injected, since the test has no SPI hardware to complete transfers.
#[cfg(test)]
mod mock {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap};
    thread_local! {
        static REGS: RefCell<BTreeMap<usize, u32>> = const { RefCell::new(BTreeMap::new()) };
        pub static WORDS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        pub static PIXELS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        pub static STATUS: core::cell::Cell<u32> = const { core::cell::Cell::new(TDF|TCF) };
    }

    pub fn delay_us(_: u32) {}
    pub fn rd(addr: usize) -> u32 {
        if addr == SR {
            STATUS.get()
        } else {
            REGS.with_borrow(|r| *r.get(&addr).unwrap_or(&0))
        }
    }
    pub fn wr(addr: usize, value: u32) {
        if addr == TDR {
            WORDS.set(WORDS.get() + 1);
            if rd(TCR) == RXMSK | 15 {
                assert_eq!(value, u32::from(rgb565(11, 13, 16).swap_bytes()));
                assert_eq!(rd16(PWM2 + 0x188) & 0x100, 0);
                PIXELS.set(PIXELS.get() + 1);
            }
        } else {
            REGS.with_borrow_mut(|r| r.insert(addr, value));
        }
    }
    pub fn rd16(addr: usize) -> u16 {
        rd(addr) as u16
    }
    pub fn wr16(addr: usize, value: u16) {
        wr(addr, value.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_transfers_and_timeouts() {
        use mock::{PIXELS, STATUS, WORDS};

        // The panel must start with one uniform fill before any menu is shown.
        wr(0x400d_8030, 0x8000_2001);
        wr(CCM + 0x6c, 3 << 26);
        assert!(unsafe { init() });
        assert_eq!(PIXELS.get(), WIDTH as usize * HEIGHT as usize);
        assert_ne!(rd16(PWM2 + 0x188) & 0x100, 0);
        assert_eq!(rd(CCM + 0x18), (3 << 26) | (2 << 4));
        assert_eq!(rd(CCM + 0x6c), (3 << 26) | (3 << 6));
        assert_eq!(rd(SPI + 0x40) & 255, 9);
        assert_eq!(rd16(PWM2 + 0x16), 14_062);
        assert_eq!(rd(IOMUXC + 0x154), 2);
        assert_eq!(rd(GPIO2 + 4), RESET | DC);
        WORDS.set(0);
        wr(0x400d_8030, 0);
        wr(CCM + 0x18, 123);
        STATUS.set(0);
        assert!(!unsafe { init() });
        assert_eq!(rd(CCM + 0x18), 123);
        assert_eq!(rd(SPI + 0x40) & 255, 62);
        assert_eq!(WORDS.get(), 0);
        for flags in [TDF, TDF | TCF | ERRORS, TDF | TCF | BUSY] {
            STATUS.set(flags);
            assert!(finish().is_err());
        }
        STATUS.set(TDF | TCF);
        wr(SPI + 0x5c, 1); // pending FIFO word
        assert!(finish().is_err());
    }

    #[test]
    fn windows_keep_high_column_bit_and_reject_wrap() {
        assert_eq!(bounds(0, 320, WIDTH), Ok([0, 0, 1, 63]));
        assert_eq!(bounds(239, 1, HEIGHT), Ok([0, 239, 0, 239]));
        assert_eq!(bounds(239, 2, HEIGHT), Err(()));
        assert_eq!(bounds(0xffff, 0xffff, WIDTH), Err(()));
        assert_eq!(bounds(0, 0, WIDTH), Err(()));
    }
}
// GPIO_AD_B0_09 is wired to ST7789 TE on both GP boards. Sample the
// edge latch rather than the pin level. No interrupt, no busy-wait.
const GPIO1: usize = 0x401b8000;
const TE: u32 = 1 << 9;
fn setup_te() {
    wr(GPIO1 + 0x14, rd(GPIO1 + 0x14) & !TE);
    wr(GPIO1 + 4, rd(GPIO1 + 4) & !TE);
    wr(IOMUXC + 0x2d0, 0);
    wr(IOMUXC + 0xe0, 0x15);
    wr(GPIO1 + 0x1c, rd(GPIO1 + 0x1c) & !TE);
    // Falling edge ends vertical blanking, when the panel starts reading
    // gate 0. A full SPI write is slower than one scan (ST7789V §8.15.4).
    wr(GPIO1 + 0xc, rd(GPIO1 + 0xc) | (3 << 18));
    wr(GPIO1 + 0x18, TE);
}
fn addressing() -> Transfer {
    // Reset scrolling across all 320 native gate lines.
    command(0x33, &[0, 0, 1, 64, 0, 0])?;
    command(0x37, &[0, 0])?;
    command(0x36, &[MADCTL])?;
    command(0x3a, &[0x55])?;
    command(0xb0, &[0, 0xf8])?;
    command(0x35, &[0])?;
    command(0x44, &[0, 0])
}

#[cfg(target_os = "none")]
fn serial_rate(burst: bool) {
    // Only touch this LPSPI instance, never retune the common root
    // while the Bluetooth controller is live. CR.MEN must be low.
    let div = if rd(0x400d8030) & 0x80013000 == 0x80002000 {
        if burst { 2 } else { 9 }
    } else {
        62
    };
    wr(CR, 0);
    wr(SPI + 0x40, if burst { div } else { 0x04040400 | div });
    wr(SPI + 0x58, if burst { 7 } else { 1 });
    wr(SR, 0x3f00);
    wr(CR, 1);
}

#[cfg(target_os = "none")]
use crate::gp180_lcd_dma as dma;
#[cfg(target_os = "none")]
#[repr(align(32))]
struct Tile([u16; 320 * 80]);
#[cfg(target_os = "none")]
#[unsafe(link_section = ".sdram_bss")]
static mut STAGE: Tile = Tile([0; 320 * 80]);
#[cfg(target_os = "none")]
#[unsafe(link_section = ".sdram_bss")]
static mut DISPLAY: Surface = Surface::blank();

#[repr(u8)]
enum FrameSync {
    Idle = 0,
    Arm,
    Waiting,
}

// Only the main loop paints, and only between complete frames. Store the
// final image actually sent, since the renderer clears and redraws text.
pub struct Surface {
    pixels: [[u16; 320]; 240],
    sent: [[u16; 320]; 240],
    left: [u16; 240],
    end: [u16; 240],
    next: usize,
    pending: bool,
    dma: bool,
    sync: FrameSync,
    sweep: bool,
    stage: u8,
    slow: bool,
    force: bool,
    request: bool,
    fault: u8,
    since: u32,
    begin: u32,
    last_te: u32,
    last_check: u32,
    pulses: u32,
    frames: u32,
    bursts: u32,
    words: u32,
    retries: u32,
    missed: u32,
    duration: u32,
    max_time: u32,
}
impl Surface {
    const fn blank() -> Self {
        Self {
            pixels: [[0; 320]; 240],
            sent: [[0; 320]; 240],
            left: [0; 240],
            end: [0; 240],
            next: 0,
            pending: false,
            dma: false,
            sync: FrameSync::Idle,
            sweep: false,
            stage: 0,
            slow: false,
            force: false,
            request: false,
            fault: 0,
            since: 0,
            begin: 0,
            last_te: 0,
            last_check: 0,
            pulses: 0,
            frames: 0,
            bursts: 0,
            words: 0,
            retries: 0,
            missed: 0,
            duration: 0,
            max_time: 0,
        }
    }
    #[cfg(target_os = "none")]
    pub unsafe fn take() -> &'static mut Self {
        let s = unsafe { &mut *core::ptr::addr_of_mut!(DISPLAY) };
        s.force = true;
        s
    }
    pub fn ready(&self) -> bool {
        !self.pending && self.stage == 0 && !self.request
    }
    pub fn request_reset(&mut self) {
        self.request = true
    }
    pub fn report(&self, ms: u32) -> [u32; 12] {
        [
            u32::from_le_bytes(*b"OGD1"),
            u32::from_le_bytes(*b"LCD2"),
            self.pulses,
            ms.wrapping_sub(self.last_te),
            self.frames,
            self.bursts,
            self.words,
            self.retries,
            self.missed,
            self.duration,
            self.max_time,
            u32::from_le_bytes([self.stage, self.fault, self.slow as u8, self.pending as u8]),
        ]
    }
    pub fn present(&mut self, ms: u32) {
        debug_assert!(self.ready());
        let mut count = 0;
        for y in 0..240 {
            let (mut x, mut b) = (self.left[y] as usize, self.end[y] as usize);
            if self.force {
                x = 0;
                b = 320;
            } else {
                let (new, old) = (&self.pixels[y], &self.sent[y]);
                while x < b && new[x] == old[x] {
                    x += 1;
                }
                while b > x && new[b - 1] == old[b - 1] {
                    b -= 1;
                }
            }
            if x >= b {
                self.end[y] = 0;
                continue;
            }
            self.left[y] = x as u16;
            self.end[y] = b as u16;
            count += b - x;
        }
        self.next = 0;
        self.pending = count > 0;
        self.sync = if count > 1024 {
            FrameSync::Arm
        } else {
            FrameSync::Idle
        };
        self.sweep = count > 25_600;
        self.force = false;
        self.begin = ms;
    }
    // Sparse updates combine nearby spans up to 80 UI rows. Both paths
    // keep bursts within 25,600 words for eDMA CITER and the staging tile.
    fn next_rect(&mut self) -> Option<(usize, usize, usize, usize)> {
        if self.sweep {
            // A tab change takes at least 37.2 ms at 33 MHz, vs ~25.5 ms
            // per TE. Send whole native lines in scan order, just behind
            // the reader and ahead of its next pass. Never restart each
            // burst at gate zero. Keep 240 pixels per gate so the writer
            // cannot overtake the reader partway through a sparse strip.
            let x = self.next;
            if x == 320 {
                return None;
            }
            // ~6.9 ms then 3 x ~10.9 ms including PCS gaps. A short
            // first tile reduces staging latency and keeps the last
            // line ahead of the next scan even with 4 ms DMA polling.
            let gates = if x == 0 { 56 } else { 88 };
            self.next += gates;
            return Some((x, 0, gates, 240));
        }
        let top = (self.next..240).find(|&y| self.end[y] != 0)?;
        let (mut a, mut b, mut h) = (self.left[top] as usize, self.end[top] as usize, 1);
        let mut cost = b - a;
        for y in top + 1..(top + 80).min(240) {
            if y > top + h + 4 {
                break;
            }
            if self.end[y] == 0 {
                continue;
            }
            let (l, r) = (self.left[y] as usize, self.end[y] as usize);
            let (u, v) = (a.min(l), b.max(r));
            let new_cost = cost + r - l;
            if (v - u) * (y + 1 - top) > new_cost + 960 + new_cost / 4 {
                break;
            }
            (a, b, h) = (u, v, y + 1 - top);
            cost = new_cost;
        }
        self.next = top + h;
        Some((a, top, b - a, h))
    }

    fn stage_rect(&mut self, stage: &mut [u16], x: usize, top: usize, w: usize, h: usize) {
        // Contiguous reads and shadow copies, transposed writes to an
        // independent cache-cleaned tile. No allocation in the audio loop.
        for dy in 0..h {
            let y = top + dy;
            let line = &self.pixels[y][x..x + w];
            for (dx, p) in line.iter().enumerate() {
                stage[dx * h + dy] = p.swap_bytes();
            }
            self.sent[y][x..x + w].copy_from_slice(line);
            self.end[y] = 0;
        }
    }

    fn synchronized(&mut self, ms: u32, pulse: bool) -> bool {
        match self.sync {
            FrameSync::Idle => return true,
            FrameSync::Arm => {
                // The ISR latch may have been set during an expensive paint.
                // Discard that sample and start the timeout *after* paint.
                self.sync = FrameSync::Waiting;
                self.since = ms;
                return false;
            }
            FrameSync::Waiting if !pulse => {
                if ms.wrapping_sub(self.since) < 36 {
                    return false;
                }
                self.missed = self.missed.wrapping_add(1);
            }
            FrameSync::Waiting => {}
        }
        self.sync = FrameSync::Idle;
        true
    }
}
#[cfg(target_os = "none")]
impl Surface {
    fn restart(&mut self, ms: u32, reason: u8) {
        dma::abort();
        self.dma = false;
        self.pending = false;
        self.request = false;
        self.force = true;
        self.retries = self.retries.wrapping_add(1);
        self.fault = reason;
        if reason != 1 {
            self.slow = true;
        }
        wr(CR, 0x302);
        delay_us(10);
        wr(CR, 0);
        wr(SPI + 0x24, 1);
        serial_rate(false);
        pin(DC, false);
        pin(RESET, false);
        self.since = ms;
        self.stage = 1;
    }
    // ST7789 reset and sleep-out timings are deadlines; keep scanning
    // keys and servicing USB, SAI and BLE throughout recovery.
    fn restart_step(&mut self, ms: u32) -> Transfer {
        let t = ms.wrapping_sub(self.since);
        match self.stage {
            1 if t >= 21 => pin(RESET, true),
            2 if t >= 131 => command(1, &[])?,
            3 if t >= 131 => command(0x11, &[])?,
            4 if t >= 131 => {
                panel_settings()?;
            }
            5 if t >= 21 => {
                command(0x29, &[])?;
                if rd16(PWM2 + 0x188) & 0x100 == 0 {
                    backlight();
                }
                self.stage = 0;
                self.last_te = ms;
                self.last_check = ms;
                return Ok(());
            }
            _ => return Ok(()),
        }
        self.stage += 1;
        self.since = ms;
        Ok(())
    }
    pub fn pump(&mut self, ms: u32) -> bool {
        if self.request {
            self.restart(ms, 1);
        }
        if self.stage != 0 {
            if self.restart_step(ms).is_err() {
                self.restart(ms, 2);
            }
            return self.stage == 0;
        }
        let pulse = rd(GPIO1 + 0x18) & TE != 0;
        if pulse {
            wr(GPIO1 + 0x18, TE);
            self.last_te = ms;
            self.pulses = self.pulses.wrapping_add(1);
        }
        // Require a real series of pulses before treating a lost TE as
        // display failure. A board without TE continues working by time.
        if self.pulses >= 4 && ms.wrapping_sub(self.last_te) > 250 && !self.dma {
            self.pulses = 0;
            self.restart(ms, 3);
            return false;
        }
        if self.tick(ms, pulse).is_err() {
            self.restart(ms, if self.dma { 4 } else { 5 });
            return false;
        }
        true
    }
    fn tick(&mut self, ms: u32, pulse: bool) -> Transfer {
        if self.dma {
            if !dma::done()? {
                return if ms.wrapping_sub(self.since) < 100 {
                    Ok(())
                } else {
                    Err(())
                };
            }
            finish()?;
            serial_rate(false);
            self.dma = false;
        }
        if ms.wrapping_sub(self.last_check) >= 2500 && !self.pending {
            // An accidental DISP OFF or scroll command can leave TE running.
            // Reassert the mode without clearing GRAM or toggling reset.
            addressing()?;
            command(0x13, &[])?;
            command(0x21, &[])?;
            command(0x29, &[])?;
            self.last_check = ms;
        }
        if !self.pending {
            return Ok(());
        }
        if !self.synchronized(ms, pulse) {
            return Ok(());
        }
        let Some((x, top, w, h)) = self.next_rect() else {
            self.pending = false;
            self.frames = self.frames.wrapping_add(1);
            self.duration = ms.wrapping_sub(self.begin);
            self.max_time = self.max_time.max(self.duration);
            return Ok(());
        };
        // DMA never observes the rendering surface. CPU owns STAGE until
        // start and cannot touch it again until done + SPI drain or abort.
        let stage = unsafe { &mut *core::ptr::addr_of_mut!(STAGE.0) };
        self.stage_rect(stage, x, top, w, h);
        command(0x2a, &bounds(top as u16, h as u16, HEIGHT)?)?;
        command(0x2b, &bounds(x as u16, w as u16, WIDTH)?)?;
        command(0x2c, &[])?;
        pin(DC, true);
        delay_us(1);
        serial_rate(!self.slow);
        wr(TCR, RXMSK | 15);
        unsafe { dma::start(stage.as_ptr(), w * h) }
        self.since = ms;
        self.dma = true;
        self.bursts = self.bursts.wrapping_add(1);
        self.words = self.words.wrapping_add((w * h) as u32);
        Ok(())
    }
}

impl opengp150_core::lcd_ui::LcdSink for Surface {
    fn fill_solid(&mut self, x0: u16, y0: u16, x1: u16, y1: u16, color: u16) {
        let end = x1.saturating_add(1).min(WIDTH);
        if x0 >= end {
            return;
        }
        for row in y0..y1.saturating_add(1).min(HEIGHT) {
            let y = row as usize;
            let slice = &mut self.pixels[y][x0 as usize..end as usize];
            if slice.iter().all(|&v| v == color) {
                continue;
            }
            slice.fill(color);
            self.left[y] = if self.end[y] == 0 {
                x0
            } else {
                self.left[y].min(x0)
            };
            self.end[y] = self.end[y].max(end);
        }
    }
}

#[cfg(test)]
mod dirty_frame_tests {
    use super::*;
    use opengp150_core::lcd_ui::LcdSink;

    fn drain(surface: &mut Surface) -> Vec<(usize, usize, usize, usize)> {
        let mut rectangles = Vec::new();
        let mut previous_end = 0;
        let mut stage = [0; 25_600];
        while let Some((x, y, w, h)) = surface.next_rect() {
            assert!(w > 0 && h > 0 && w * h <= 25600 && x + w <= 320 && y + h <= 240);
            let (start, len) = if surface.sweep { (x, w) } else { (y, h) };
            assert!(start >= previous_end);
            previous_end = start + len;
            surface.stage_rect(&mut stage, x, y, w, h);
            for (i, word) in stage[..w * h].iter().enumerate() {
                assert_eq!(word.swap_bytes(), surface.pixels[y + i % h][x + i / h]);
            }
            rectangles.push((x, y, w, h));
        }
        assert!(surface.sent == surface.pixels);
        surface.pending = false;
        rectangles
    }

    #[test]
    fn full_then_repaint_and_sparse_damage() {
        let mut f = Surface::blank();
        f.force = true;
        f.present(0);
        assert_eq!(
            drain(&mut f),
            vec![
                (0, 0, 56, 240),
                (56, 0, 88, 240),
                (144, 0, 88, 240),
                (232, 0, 88, 240)
            ]
        );
        for c in [123, 0] {
            f.fill_solid(0, 0, 319, 239, c);
        }
        f.present(80);
        assert!(f.ready());
        assert!(drain(&mut f).is_empty());
        f.fill_solid(311, 5, 316, 11, 45);
        f.fill_solid(0, 232, 1, 239, 96);
        f.present(150);
        assert_eq!(drain(&mut f), vec![(311, 5, 6, 7), (0, 232, 2, 8)]);
    }

    #[test]
    fn shared_calibration_page_sends_only_visible_changes() {
        use opengp150_core::lcd_ui::render_auto_trim_wizard_incremental as render;
        let mut f = Surface::blank();
        f.force = true;
        render(&mut f, true, 5000, 0.1, 0.05, 0, 6);
        f.present(0);
        assert!(matches!(f.sync, FrameSync::Arm));
        assert_eq!(drain(&mut f).len(), 4);
        // A redraw may clear and restore text without changing the final image.
        render(&mut f, false, 5000, 0.1, 0.05, 0, 6);
        f.present(50);
        assert!(f.ready());
        assert!(drain(&mut f).is_empty());
        render(&mut f, false, 4000, 0.8, 0.75, 0, -2);
        f.present(100);
        let changed = drain(&mut f);
        assert!(!changed.is_empty());
        assert!(changed.iter().all(|&(_, top, _, _)| top > 26));
    }

    #[test]
    fn sync_rejects_edges_during_paint_and_bounds_missing_te_across_rollover() {
        let mut f = Surface::blank();
        f.force = true;
        f.present(0);
        assert!(!f.synchronized(41, true));
        assert!(!f.synchronized(66, false));
        assert!(f.synchronized(67, true));
        assert!(f.synchronized(81, false)); // no delay between DMA bursts
        assert_eq!(f.missed, 0);
        drain(&mut f);
        f.force = true;
        f.present(u32::MAX - 32);
        assert!(!f.synchronized(u32::MAX - 16, false));
        assert!(!f.synchronized(18, false));
        assert!(f.synchronized(19, false));
        assert_eq!(f.missed, 1);
    }

    #[test]
    fn every_changed_pixel_is_in_exactly_one_burst() {
        let mut f = Surface::blank();
        let mut state = 273u32;
        let mut random = |n: u32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state % n) as u16
        };
        for t in 0..96 {
            for _ in 0..20 {
                let (x, y) = (random(320), random(240));
                f.fill_solid(x, y, x + random(180), y + random(72), random(65536));
            }
            f.present(t);
            assert!(!drain(&mut f).is_empty());
        }
    }
}
