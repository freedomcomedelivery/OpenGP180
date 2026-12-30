// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 standalone firmware. Code stays in ITCM during preset saves.
use crate::{
    clocks, gp180_audio as audio, gp180_bt as bt, gp180_enc, gp180_engine as engine, gp180_lcd,
    gp180_midi::{Requests, State},
    gp180_midi_in as jack,
    gp180_play::{Bank, Player, status_frame},
    gp180_rig::Rig,
    gp180_ui as ui, shift, usb1,
};
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use opengp150_core::{
    EncoderFilter,
    device::io,
    panel::{Events, Output, Panel180},
};

struct BankStore<'a> {
    rig: &'a mut Rig,
    lib: &'a mut crate::gp180_profile::Library,
    ready: bool,
}
// Created only by the single foreground dispatcher after audio publication.
impl crate::gp180_bank::Storage for BankStore<'_> {
    fn generation(&self) -> u32 {
        unsafe { crate::gp180_store::status()[2] }
    }
    fn profile_valid(&mut self, index: u8) -> bool {
        unsafe { self.lib.valid(index) }
    }
    fn commit(
        &mut self,
        expected: u32,
        bytes: &[u8],
        bank: u8,
        previous: &Bank,
        patches: &Bank,
        mask: u8,
    ) -> bool {
        self.ready
            && self
                .rig
                .import(expected, bytes, bank, previous, patches, mask)
    }
}

#[used]
#[unsafe(link_section = ".rodata.itcm.stage")]
static STAGE: [u8; b"OpenGP180-StageE1-ITCM".len()] = *b"OpenGP180-StageE1-ITCM";

// Use the common build record so a packaged image can be traced to its source.
// The loader and earlier tools still identify this boot layout by STAGE.
#[used]
#[unsafe(link_section = ".rodata.itcm.identity")]
static FW_BUILD_ID_BLOCK: [u8; opengp150_core::OGPB_BLOCK_LEN] =
    opengp150_core::FwBuildIdentity::current_block();

#[repr(C)]
#[derive(Copy, Clone)]
union Vector {
    irq: unsafe extern "C" fn(),
    handler: unsafe extern "C" fn() -> !,
    sp: u32,
}
#[used]
#[unsafe(link_section = ".vector_table")]
static VECTORS: [Vector; 176] = {
    let mut vectors = [Vector { handler: fault }; 176];
    vectors[0] = Vector { sp: 0x20008000 };
    vectors[1] = Vector {
        handler: Reset_Handler,
    };
    vectors[24] = Vector {
        irq: crate::gp180_bt::irq,
    };
    vectors[26] = Vector { irq: audio::irq };
    vectors[36] = Vector { irq: jack::irq };
    vectors[40] = Vector {
        irq: crate::gp180_power::uart5_irq,
    };
    vectors[129] = Vector { irq: usb_irq };
    vectors
};
#[unsafe(link_section = ".text.itcm_irq")]
unsafe extern "C" fn usb_irq() {
    unsafe {
        usb1::handle_irq();
    }
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.Reset_Handler")]
unsafe extern "C" fn Reset_Handler() -> ! {
    core::arch::naked_asm!(
        "cpsid i",
        "ldr r0, =_stack_start",
        "msr msp, r0",
        "movs r0, #0",
        "msr control, r0",
        "msr basepri, r0",
        "msr faultmask, r0",
        "ldr r1, =0xe000ed88",
        "ldr r2, [r1]",
        "orr r2, r2, #0xf00000",
        "str r2, [r1]",
        "dsb sy",
        "isb sy",
        "ldr r1, =0xe000ed08",
        "str r0, [r1]",
        "ldr r1, =0xe000e010",
        "str r0, [r1]",
        "dsb sy",
        "isb sy",
        "b {init}",
        ".ltorg",
        init = sym init
    )
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stop()
}
#[unsafe(link_section = ".text.itcm_boot")]
unsafe extern "C" fn fault() -> ! {
    stop()
}
#[unsafe(link_section = ".text.itcm_boot")]
fn stop() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

const GPIO1: usize = 0x401b8000;
const GPIO2: usize = 0x401bc000;
const MUX: usize = 0x401f8000;
const CYCLES: usize = 0xe0001004;

#[inline(always)]
pub(super) unsafe fn get(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}
#[inline(always)]
pub(super) unsafe fn put(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}
#[inline(always)]
pub(super) unsafe fn mask(addr: usize, clear: u32, set: u32) {
    unsafe { put(addr, (get(addr) & !clear) | set) }
}

// Scale delays after CPU changes. Never wait indefinitely on a stopped DWT.
#[inline(never)]
#[unsafe(link_section = ".text.itcm_boot")]
pub(super) fn delay_us(us: u32) {
    let goal = us.saturating_mul(clocks::current_cpu_hz() / 1_000_000);
    unsafe {
        let start = get(CYCLES);
        for _ in 0..goal.saturating_add(8) {
            if get(CYCLES).wrapping_sub(start) >= goal {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

#[inline(always)]
pub(super) unsafe fn level(port: usize, pin: u8, high: bool) {
    unsafe { put(port + if high { 0x84 } else { 0x88 }, 1 << pin) }
}
pub(super) unsafe fn gpio(port: usize, pin: u8, offset: usize, pad: u32, out: Option<bool>) {
    unsafe {
        let bit = 1u32 << pin;
        mask(port + 4, bit, 0);
        if let Some(high) = out {
            level(port, pin, high);
        }
        put(MUX + offset + 0x1f0, pad);
        put(MUX + offset, 0x15);
        if out.is_some() {
            mask(port + 4, 0, bit);
        }
    }
}

unsafe fn pins() {
    unsafe {
        // MCUXpresso CCGR0.CG15 GPIO2, CCGR1.CG13 GPIO1, CCGR4.CG1 IOMUXC.
        mask(0x400fc068, 0, 3 << 30);
        mask(0x400fc06c, 0, 3 << 26);
        mask(0x400fc078, 0, (3 << 2) | (3 << 4));
        mask(0x400fc070, 0, (3 << 26) | (3 << 22));
        mask(0x400fc07c, 0, (3 << 6) | (3 << 18));
        core::arch::asm!("dsb sy");
        // GP-180 1.1.1 init at 0x5324. Keep analog output muted during setup.
        // Power::new holds the USB boost enable low in both sink modes.
        for pin in [4u8, 10, 13] {
            gpio(GPIO2, pin, 0x13c + 4 * pin as usize, 0x1b0b0, Some(false));
        }
        // GP-180 1.1.1 0xcfc8, 0xcc78, 0xb18c, 0xb210. Analog bypass is
        // active low on B0_12. Keep the input isolated from L/MONO even
        // during DSP bypass, mute and USB probes. Preload high before GDIR.
        gpio(GPIO2, 12, 0x16c, 0x1b0b0, Some(true));
        gpio(GPIO1, io::CODEC_GPIO1_RESET, 0x12c, 0x1b0b0, Some(false));
        gpio(GPIO1, 24, 0x11c, 0, None);
        gpio(GPIO1, 26, 0x124, 0, None);
        gpio(GPIO1, 11, 0x0e8, 0, None); // active-high charger status
        for (pin, mux, dir) in [
            (11, 0x168, Some(false)),
            (14, 0x174, Some(false)),
            (21, 0x190, Some(true)),
            (24, 0x19c, None),
            (25, 0x1a0, Some(false)),
            (15, 0x178, Some(false)),
        ] {
            gpio(GPIO2, pin, mux, 0x1b0b0, dir);
        }
        // SAI1 peripheral root = PLL4 /4 /8. Keep external MCLK, LRCK and
        // BCLK inputs. Clock source and IOMUX settings match the stock table.
        mask(0x400ac004, 1 << 19, 0);
        clocks::set_audio_pll_rate(48_000);
        mask(0x400fc028, 0x1ff, 7 << 6);
        mask(0x400fc01c, 3 << 10, 2 << 10);
        for offset in [0x130usize, 0x134, 0x138, 0x13c, 0x144, 0x148] {
            put(
                MUX + offset + 0x1f0,
                if offset < 0x13c { 0x10b0 } else { 0x1b0b0 },
            );
            put(MUX + offset, 3);
        }
        for (off, v) in [(0x598, 0), (0x59c, 0), (0x5a8, 1), (0x5ac, 1)] {
            put(MUX + off, v);
        }
        for (pin, off) in [(4, 0x1e4), (5, 0x1e8)] {
            gpio(0x401c0000, pin, off, 0x1b0b0, Some(true));
        }
        crate::gp180_phones::init();
        gp180_enc::init();
    }
}

unsafe fn scan(panel: &mut Panel180, ms: u32, out: Output) -> (Events, u32) {
    unsafe {
        level(GPIO2, io::SR_DIRECT_LED_GPIO2, out.gpio2_15);
        let rx = shift::exchange(
            out.tx,
            |pin, high| {
                level(GPIO2, pin, high);
                for _ in 0..12 {
                    core::arch::asm!("nop", options(nomem, nostack, preserves_flags));
                }
            },
            |pin| get(GPIO2 + 8) & (1 << pin) != 0,
        );
        let port = get(GPIO1 + 8);
        (
            panel.scan(rx, port & (1 << 24) != 0, port & (1 << 26) != 0, ms),
            (port >> 11) & 1,
        )
    }
}

#[unsafe(no_mangle)]
static mut C1_STATUS: [u32; 8] = [0; 8];

#[unsafe(link_section = ".text.itcm_boot")]
unsafe fn clear_ram() {
    unsafe {
        unsafe extern "C" {
            static mut __sbss: u32;
            static mut __ebss: u32;
            static mut __s_dma: u32;
            static mut __e_dma: u32;
            static mut __s_ram: u32;
            static mut __e_ram: u32;
        }
        for (mut dst, end) in [
            (addr_of_mut!(__sbss), addr_of_mut!(__ebss)),
            (addr_of_mut!(__s_dma), addr_of_mut!(__e_dma)),
            (addr_of_mut!(__s_ram), addr_of_mut!(__e_ram)),
        ] {
            while (dst as usize) < end as usize {
                write_volatile(dst, 0);
                dst = dst.wrapping_add(1);
            }
        }
    }
}

// Run completely from ITCM until the app stored in external RAM is verified.
// A warm jump from the USB loader may leave S2 incomplete. Reload it using
// the GP-180 single-lane NOR reader in that case, never the GP-150 driver.
#[unsafe(link_section = ".text.itcm_boot")]
#[inline(never)]
unsafe fn image_ok(bytes: usize, expected: u32) -> bool {
    let mut crc = !0u32;
    for i in (0..bytes).step_by(4) {
        crc ^= unsafe { get(0x80000000 + i) };
        for _ in 0..32 {
            crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc == expected
}
#[unsafe(link_section = ".text.itcm_boot")]
unsafe extern "C" fn init() -> ! {
    unsafe extern "C" {
        static __end_itcm: u32;
        static __eimage: u32;
        static __sidata: u32;
        static mut __sdata: u32;
        static mut __edata: u32;
        static mut __sext: u32;
        static mut __eext: u32;
    }
    unsafe {
        if get(0xe000ed00) & 0xff0f_fff0 != 0x410f_c270 {
            stop()
        }
        for n in 0..5 {
            put(0xe000e180 + n * 4, u32::MAX);
            put(0xe000e280 + n * 4, u32::MAX);
        }
        // No clock-tree or SDRAM reprogramming. Use the loader's live SEMC
        // mapping, and keep all eDMA/USB buffers in MPU region 6 (16 KiB).
        crate::hal::system_init(0);
        clear_ram();
        // Warm handoff may need NOR delays before the .data copy.
        clocks::publish_clock_step(io::NOMINAL_HZ, io::NOMINAL_HZ / 4);
        let trailer = core::ptr::addr_of!(__end_itcm) as usize;
        let bytes = (core::ptr::addr_of!(__eimage) as usize).wrapping_sub(0x80000000);
        if !(4..=0x300000).contains(&bytes)
            || bytes % 4 != 0
            || get(trailer) != u32::from_le_bytes(*b"S2C1")
            || get(trailer + 4) as usize != bytes
        {
            stop()
        }
        let crc = get(trailer + 8);
        if !image_ok(bytes, crc) {
            mask(0x400fc078, 0, 3 << 2);
            clocks::enable_usb1_phy_clock();
            let source = 0x38028 + trailer as u32 + 12;
            if !crate::gp180_store::read_image(source, bytes) || !image_ok(bytes, crc) {
                stop()
            }
        }
        crate::hal::enable_l1_caches();
        let mut src = core::ptr::addr_of!(__sidata);
        let mut dst = addr_of_mut!(__sdata);
        while dst < addr_of_mut!(__edata) {
            write_volatile(dst, core::ptr::read_volatile(src));
            dst = dst.wrapping_add(1);
            src = src.wrapping_add(1);
        }
        let start = addr_of_mut!(__sext) as usize;
        let end = addr_of_mut!(__eext) as usize;
        core::ptr::write_bytes(start as *mut u8, 0, end - start);
        run()
    }
}

// Release directory scans and legacy migration scratch before the USB
// editor runs. Audio interrupts and the foreground share the DTCM stack.
#[inline(never)]
unsafe fn mount_rig(p: &mut Player) -> (&'static mut Rig, bool) {
    unsafe {
        let mut record = [0; crate::gp180_store::MAX];
        let mut extra_len = 0;
        let valid_store = if let Some(n) = crate::gp180_store::load(&mut record) {
            let root_size = crate::gp180_play::RECORD;
            if n > root_size
                && opengp150_core::performance::rig::valid_directory(&record[root_size..n])
            {
                extra_len = n - root_size;
            }
            let restored = p.restore(&record[..n - extra_len]);
            if !restored {
                p.write_error = true;
            }
            restored
        } else {
            crate::gp180_store::status()[1] == 1 // erased, with no I/O failure
        };
        engine::init();
        engine::with(crate::gp180_ui::configure);
        let directory = &record[crate::gp180_play::RECORD..][..extra_len];
        if valid_store
            && directory.last().copied().unwrap_or(0) == 0
            && let Some(settings) = crate::gp180_store::previous_settings(directory.is_empty(), p)
        {
            engine::with(|n| n.global = settings);
        }
        let rig = crate::gp180_rig::init(p, directory);
        (rig, valid_store)
    }
}

#[inline(never)]
unsafe fn run() -> ! {
    unsafe {
        if get(0x400fc080) & 3 != 0 {
            usb1::detach_bus();
        }
        pins();
        let mut panel = Panel180::new();
        // The foreground owns all 99 MIDI projections for the life of run().
        // Keep their storage off the shared main/interrupt stack.
        static INITIAL: Player = Player::new();
        #[unsafe(link_section = ".sdram_bss")]
        static mut PLAYER: core::mem::MaybeUninit<Player> = core::mem::MaybeUninit::uninit();
        let ptr = (&raw mut PLAYER).cast::<Player>();
        core::ptr::copy_nonoverlapping(&raw const INITIAL, ptr, 1);
        let p = &mut *ptr;
        let mut requests = Requests::new();
        let mut master = crate::gp180_input::Master::init();
        scan(&mut panel, 0, p.leds());
        let boot_lcd = gp180_lcd::init();
        usb1::init(); // PLL3 may also feed the inherited NOR clock.
        let (rig, mut valid_store) = mount_rig(p);
        // Zero-initialized SDRAM. This receiver belongs only to the foreground.
        use opengp150_core::performance::rig::Editor;
        #[unsafe(link_section = ".sdram_bss")]
        static mut EDITOR: Editor = Editor::new();
        let editor = &mut *addr_of_mut!(EDITOR);
        let surface = gp180_lcd::Surface::take();
        if !boot_lcd {
            surface.request_reset();
        }
        let mut back_at = None;
        let mut lib = crate::gp180_profile::Library::new();
        // Resolve the saved SNAP key assignment before validating a profile.
        rig.refresh(p);
        let previous = p.patch();
        let pc = p.preset;
        lib.prepare(p, previous, pc);
        let mut enc = [EncoderFilter::default(); 4];
        jack::init();
        let mut power_ctl = crate::gp180_power::Power::new();
        let mut battery = crate::gp180_battery::Battery::default();
        let mut last_rx = (false, 0, 0);
        let mut fs_mode = 255;
        let mut fs_ready = false;
        let mut fs_start = 0;
        let codec = audio::start();
        audio::update(p, &mut lib); // also enables IRQs
        let (mut ms, mut loops) = (0u32, 0u32);
        let mut last = get(CYCLES);
        let mut fractional_cycles = 0u32;
        let mut cable = usb1::Cable::new();
        let mut last_draw = 0u32.wrapping_sub(50);
        let (mut blocks, mut errors, mut peak) = (0u32, 0u32, 0u8);
        let mut audio_ok = false;
        loop {
            let per_ms = clocks::current_cpu_hz() / 1000;
            cable.poll(ms);
            let hp = crate::gp180_phones::poll(ms, engine::trrs());
            audio::phones(hp & 1 != 0);
            engine::poll(ms);
            let (mut e, power) = scan(&mut panel, ms, p.leds());
            let knobs = gp180_enc::read(&mut enc);
            let previous = p.patch();
            let pc = p.preset;
            let before = State::capture(p);
            let moved = master.poll(ms, &mut p.volume);
            p.master_moved |= moved;
            let fs = engine::brief(|n| {
                n.drain_pending_exp_disengage();
                master.expression(n);
                ui::external_fs_mode(&n.global)
            });
            if fs != fs_mode {
                jack::set_fs_mode(fs);
                fs_mode = fs;
                fs_ready = false;
                fs_start = ms;
            }
            let mask = jack::fs_mask(fs);
            if !fs_ready && ms.wrapping_sub(fs_start) >= 20 && (e.raw | e.down) & mask == 0 {
                fs_ready = true;
            }
            let allowed = !(3 << 24) | if fs_ready { mask } else { 0 };
            e.down &= allowed;
            e.rising &= allowed;
            e.falling &= allowed;
            e.hold &= allowed;
            e.combo &= allowed;
            if e.combo.count_ones() < 2 {
                e.combo = 0;
            }
            // Ignore switches held during the bootloader handoff.
            if ms >= 60 {
                rig.control(p, e, knobs, ms);
            }
            let (source, channel, trs_enabled, feedback) = engine::brief(|n| {
                let g = &n.global;
                (
                    g.midi_in_source,
                    g.midi_channel,
                    g.ext_jack_mode != 1,
                    g.midi_tx_feedback,
                )
            });
            p.source = source;
            p.channel = channel;
            jack::set_enabled(trs_enabled);
            let rx = jack::stats();
            let state = (rx.enabled, rx.errors, rx.dropped);
            if state != last_rx {
                p.reset_trs();
                last_rx = state;
            }
            if rx.enabled && !p.commit {
                for _ in 0..128 {
                    let Some(byte) = jack::pop() else { break };
                    rig.trs_byte(p, byte, ms);
                }
            }
            let mut reply = 0;
            if moved || e.rising != 0 || knobs != [0; 4] {
                audio::probe(false);
            }
            for _ in 0..128 {
                if p.commit {
                    break;
                }
                let Some(b) = usb1::poll_midi_rx_byte() else {
                    break;
                };
                if editor.byte(b, rig, p, valid_store, |frame| {
                    usb1::send_midi_sysex(frame);
                }) {
                    reply = p.query;
                    match reply {
                        5 => audio::probe(true),
                        11 => audio::full_probe(false),
                        23 => audio::full_probe(true),
                        7 => audio::probe(false),
                        _ => {}
                    }
                }
            }
            // Include physical and USB changes, never echo incoming BLE.
            let after = State::capture(p);
            let can_send = feedback && p.bluetooth && bt::connected();
            // Use the panel's existing 1.5 ms spacing to service the JieLi
            // handshake. An arriving packet can finish and get its ACK before
            // we redraw the LCD. Neither DMA nor audio interrupts are masked.
            let service_radio = p.bluetooth && !p.commit;
            if !p.commit {
                let start = if p.bluetooth { get(CYCLES) } else { 0 };
                let enabled = p.bluetooth;
                let mut now = ms;
                for _ in 0..100 {
                    p.link = bt::poll(
                        now,
                        enabled,
                        |b| rig.ble_byte(p, b, now),
                        |s| requests.push(s),
                    );
                    if !enabled {
                        break;
                    }
                    let elapsed = get(CYCLES).wrapping_sub(start);
                    if elapsed >= per_ms * 3 / 2 {
                        break;
                    }
                    now = ms.wrapping_add(elapsed / per_ms);
                    delay_us(16);
                }
            }
            rig.refresh(p);
            p.drain_feedback(|msg| {
                usb1::send_midi_short(msg);
            });
            lib.prepare(p, previous, pc);
            if audio::overloaded() && p.native_slot {
                p.reject_profile(p.patch(), p.preset);
                p.profile_error = 4;
            }
            audio::update(p, &mut lib);
            if can_send && bt::connected() {
                // Only advertise changes that survived profile validation
                // and were not superseded by BLE in this same interval.
                if after != before && after == State::capture(p) {
                    after.changes(&before, |msg| bt::send(msg));
                }
            }
            if p.commit {
                rig.refresh(p);
                valid_store |= rig.save(p, ms);
            } else {
                rig.background(p, ms, valid_store);
            }
            if p.bluetooth && bt::connected() {
                let prior = p.patch();
                let prior_pc = p.preset;
                let prior_bank = p.bank;
                requests.banks(
                    p,
                    &mut BankStore {
                        rig,
                        lib: &mut lib,
                        ready: valid_store,
                    },
                    |msg| bt::send(msg),
                );
                rig.refresh(p);
                if p.patch() != prior
                    || prior_pc != p.preset
                    || prior_bank != p.bank
                    || p.loaded != p.patch().profile
                {
                    lib.prepare(p, prior, prior_pc);
                    audio::update(p, &mut lib);
                }
            }
            // Long BACK also works with an unresponsive display.
            if e.rising & (1 << 14) != 0 {
                back_at = Some(ms);
            }
            if e.down & (1 << 14) == 0 {
                back_at = None;
            }
            let reset = back_at.is_some_and(|t| ms.wrapping_sub(t) >= 2000);
            if reset || reply == 39 {
                surface.request_reset();
                back_at = None;
            }
            let lcd = surface.pump(ms);
            if ms.wrapping_sub(last_draw) >= 50 {
                last_draw = ms;
                let (n, err) = audio::counts();
                let healthy = n.wrapping_sub(blocks) >= 8 && err == errors && n >= 96;
                if healthy != audio_ok {
                    audio_ok = healthy;
                    level(GPIO2, 13, healthy);
                    audio::open(healthy);
                }
                (blocks, errors) = (n, err);
                peak = audio::take_peak().max(peak.saturating_sub(12));
                if lcd && surface.ready() {
                    rig.frame(p, surface, peak, ms);
                    surface.present(ms);
                }
            }
            loops = loops.wrapping_add(1);
            let report = [
                u32::from_le_bytes(*b"OGC1"),
                loops,
                ms,
                e.raw,
                e.down,
                p.status(),
                power,
                u32::from(lcd)
                    | (u32::from(usb1::is_configured()) << 1)
                    | (u32::from(audio_ok) << 2),
            ];
            write_volatile(addr_of_mut!(C1_STATUS), report);
            let packet = |reply: u8| {
                if matches!(reply, 9 | 13 | 15 | 17 | 19 | 21 | 25 | 27 | 29 | 31) {
                    let patch = p.patch();
                    let mut data = [0u32; 12];
                    data[0] = u32::from_le_bytes(*b"OGD1");
                    data[1..5].copy_from_slice(&crate::gp180_store::status());
                    data[5] = u32::from_le_bytes([
                        patch.profile,
                        p.loaded,
                        p.profile_error,
                        patch.output,
                    ]);
                    data[6] = u32::from_le_bytes([
                        patch.params[10],
                        patch.params[11],
                        p.ble_count as u8,
                        p.master_moved as u8,
                    ]);
                    for (dest, src) in data[7..10].iter_mut().zip(patch.order.chunks_exact(4)) {
                        *dest = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                    }
                    let [last, max, late] = audio::timing();
                    data[10] = last;
                    data[11] = max;
                    if reply == 25 {
                        for (word, chunk) in data[1..7]
                            .iter_mut()
                            .zip(patch.local.as_flattened().chunks_exact(4))
                        {
                            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        }
                        data[7] = p.status();
                        data[8] = u32::from(hp);
                        data[9] = (get(GPIO2 + 8) >> 12) & 1;
                        data[10] = p.volume.into();
                        data[11] = audio::dac_peak();
                    }
                    if reply == 27 {
                        let bt = crate::gp180_bt::status();
                        for (word, chunk) in data[1..5].iter_mut().zip(bt.chunks_exact(4)) {
                            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        }
                        data[5] = p.ble_count;
                        for (word, chunk) in data[6..10].iter_mut().zip(bt[16..].chunks_exact(4)) {
                            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        }
                    }
                    if reply == 29 {
                        data[1..].copy_from_slice(&crate::gp180_bt::counters());
                    }
                    if reply == 31 {
                        data[1..7].copy_from_slice(&p.ble_trace);
                        data[7] = p.ble_count;
                        data[8] = ms;
                        data[9] = late;
                        data[10] = errors;
                        data[11] = blocks;
                    }
                    if reply == 21 {
                        data[1..].copy_from_slice(&crate::gp180_store::extra());
                    }
                    if reply == 19 {
                        data[1..].copy_from_slice(&audio::costs());
                    }
                    if reply == 17 {
                        data[1..5].copy_from_slice(&crate::gp180_store::diagnostics());
                    }
                    if reply == 15 {
                        data[1] = late;
                        data[2] = p.ble_count;
                        data[3] = p.status();
                        data[4] = p.volume.into();
                        for (dest, src) in
                            data[7..10].iter_mut().zip(p.profile_name.chunks_exact(4))
                        {
                            *dest = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                        }
                    }
                    let mut packet = status_frame(data);
                    packet[4] = 10;
                    packet
                } else if reply == 3 {
                    let mut packet = status_frame(p.panel_report());
                    packet[4] = 4;
                    packet
                } else {
                    let mut data = [0; 12];
                    data[..8].copy_from_slice(&report);
                    let (n, err) = audio::counts();
                    data[8..].copy_from_slice(&[n, err, codec, peak as u32]);
                    status_frame(data)
                }
            };
            if matches!(reply, 41 | 43 | 45 | 47) {
                let mut data = [0; 12];
                data[0] = u32::from_le_bytes(*b"OGD1");
                match reply {
                    47 => data = rig.preset_report(p),
                    41 => engine::brief(|n| {
                        let g = &n.global;
                        data[1] = u32::from(n.exp2_raw);
                        data[2] = u32::from(ui::exp2_percent(n.exp2_raw, g));
                        data[3] = u32::from_le_bytes([
                            g.ext_jack_mode,
                            ui::external_fs_mode(g),
                            g.exp2_target,
                            g.output_vol,
                        ]);
                        data[4] = u32::from(g.exp2_cal_min);
                        data[5] = u32::from(g.exp2_cal_max);
                        data[6] = u32::from_le_bytes([
                            g.exp_curve,
                            g.exp_invert as u8,
                            g.exp2_auto_engage,
                            g.auto_save_preset as u8,
                        ]);
                        data[7..10].copy_from_slice(&rig.saves);
                        data[10] = crate::gp180_store::status()[2];
                        // Live parameter on the factory EXP2 assignment,
                        // independent of the saved D5 compatibility view.
                        let link = n.ctrl_map.exp[2];
                        let s = (link.slot as usize).min(n.dsp.slots.len() - 1);
                        let params = &n.dsp.slots[s].params;
                        data[11] = params
                            .get(link.param as usize)
                            .copied()
                            .unwrap_or(0.)
                            .to_bits();
                    }),
                    43 => {
                        data[1..9].copy_from_slice(&power_ctl.status());
                        data[9] = audio::timing()[0];
                        data[10] = audio::timing()[2];
                        data[11] = ms;
                    }
                    _ => {
                        for (words, s) in data[1..10].chunks_exact_mut(3).zip(p.inputs) {
                            words.copy_from_slice(&[s.received, s.applied, s.last]);
                        }
                        let r = jack::stats();
                        data[10] = r.bytes;
                        data[11] = u32::from_le_bytes([
                            r.errors.min(255) as u8,
                            r.dropped.min(255) as u8,
                            source | (u8::from(r.enabled) << 7),
                            channel,
                        ]);
                    }
                }
                let mut msg = status_frame(data);
                msg[4] = 10;
                usb1::send_midi_sysex(&msg);
            } else if matches!(reply, 37 | 39) {
                let mut msg = status_frame(surface.report(ms));
                msg[4] = 10;
                usb1::send_midi_sysex(&msg);
            } else if reply == 35 {
                let mut msg = status_frame(rig.report(p));
                msg[4] = 10;
                usb1::send_midi_sysex(&msg);
            } else if reply == 33 {
                let mut data = [0; 12];
                data[0] = u32::from_le_bytes(*b"OGD1");
                data[1..5].copy_from_slice(&[
                    requests.received,
                    requests.ignored,
                    requests.full,
                    requests.last,
                ]);
                data[5..11].copy_from_slice(&bt::midi_stats());
                data[11] = bt::connected() as u32;
                let mut msg = status_frame(data);
                msg[4] = 10;
                usb1::send_midi_sysex(&msg);
            } else if reply != 0 {
                usb1::send_midi_sysex(&packet(reply));
            }
            if p.bluetooth && bt::connected() {
                requests.drain(p, packet, |msg| bt::send(msg));
            } else {
                requests.clear();
                p.reset_ble();
            }
            if !service_radio {
                delay_us(1500);
            }
            let now = get(CYCLES);
            let dt = now.wrapping_sub(last);
            last = now;
            // A typical iteration lasts ~1.5 ms. Rounding each poll down
            // made the original panel clock lag real time by one third.
            let cycles = dt.saturating_add(fractional_cycles);
            fractional_cycles = cycles % per_ms;
            ms = ms.wrapping_add(cycles / per_ms);
            let (mode, charge) = engine::brief(|n| (n.global.cpu_mode, n.global.usb_charge));
            if power_ctl.poll(ms, mode, charge) {
                battery.clock_step();
                fractional_cycles = (fractional_cycles as u64
                    * (clocks::current_cpu_hz() / 1000) as u64
                    / per_ms as u64) as u32;
            }
            battery.poll(ms, master.cell.take());
        }
    }
}
