// SPDX-License-Identifier: GPL-3.0-only
// GP-180 Bluetooth control over the dedicated LPSPI1 slave. The JieLi is
// the SPI master. Audio arrives independently on SAI1 RX slots 1 and 4.
// Local GP-180 v1.1.1 ITCM evidence: 0x5b30 init, 0x5c54 request, 0x5d0c
// completion, 0xc880/0xc890 names. GPIO/pad values from gp_inputs.panel_setup.
// IRQ8 drops the handshake lines as soon as the 172-byte DMA burst ends.
// Only the foreground loop owns the protocol, DMA buffers and MIDI state.

use crate::{
    edma::{self, Tcd},
    gp180_board::{delay_us, get, mask, put},
    hal::dsb,
};
use core::{
    ptr::addr_of_mut,
    sync::atomic::{
        AtomicBool, AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};
use opengp150_core::{
    Device,
    bt_proto::{BtLinkState, LPSPI1_DMA_FRAME_LEN as LEN},
};

const SPI: usize = 0x4039_4000;
const GPIO1: usize = 0x401b_8000;
const GPIO2: usize = 0x401b_c000;
const MUX: usize = 0x401f_8000;
const READY: u32 = 1 << 8;
const TRIGGER: u32 = 1 << 9;
const REQUEST: u32 = 1 << 10;
const RX: u8 = 24;
const TX: u8 = 8;
const DMA_MASK: u32 = (1 << RX) | (1 << TX);

#[repr(align(32))]
struct Frame([u8; LEN]);

// Frame storage shares the non-cacheable USB and SAI DMA region.
// init_defaults() sets the nonzero protocol defaults in place on first use.
#[cfg_attr(target_os = "none", unsafe(link_section = ".sdram_bss"))]
static mut LINK: BtLinkState = BtLinkState::new();
#[cfg_attr(target_os = "none", unsafe(link_section = ".ocram_dma"))]
static mut INPUT: Frame = Frame([0; LEN]);
#[cfg_attr(target_os = "none", unsafe(link_section = ".ocram_dma"))]
static mut OUTPUT: Frame = Frame([0; LEN]);

// The ISR never dereferences the foreground Bus or buffers. Only RX generates
// an interrupt. The DONE bit remains set until the foreground releases DMA.
static READING: AtomicBool = AtomicBool::new(false);
static COMPLETE: AtomicBool = AtomicBool::new(false);
static IRQS: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
struct Counts {
    rx_timeout: u32,
    tx_timeout: u32,
    dma: u32,
    fifo: u32,
    invalid: u32,
    rejected: u32,
    last_bad: u32,
    ack: u32,
    short: u32,
    sysex: u32,
    rejected_tx: u32,
}

struct Bus {
    initialized: bool,
    active: bool,
    receiving: bool,
    started: u32,
    last_tick: u32,
    last_poll: u32,
    counts: Counts,
}
static mut BUS: Bus = Bus {
    initialized: false,
    active: false,
    receiving: false,
    started: 0,
    last_tick: 0,
    last_poll: 0,
    counts: Counts {
        rx_timeout: 0,
        tx_timeout: 0,
        dma: 0,
        fifo: 0,
        invalid: 0,
        rejected: 0,
        last_bad: 0,
        ack: 0,
        short: 0,
        sysex: 0,
        rejected_tx: 0,
    },
};

unsafe fn idle() {
    unsafe {
        put(SPI + 0x1c, 0);
        for ch in [TX, RX] {
            edma::disable_request(ch);
            edma::clear_interrupt(ch);
            edma::clear_done(ch);
        }
        dsb();
    }
}

unsafe fn init() {
    unsafe {
        // CCGR1.CG0 LPSPI1. The LCD initialized the shared SPI root.
        mask(0x400f_c06c, 0, 3);
        dsb();
        put(GPIO2 + 0x88, READY | TRIGGER);
        mask(GPIO2 + 4, 0, READY | TRIGGER);
        mask(GPIO1 + 4, REQUEST, 0);
        for offset in [0x0e4, 0x15c, 0x160] {
            put(MUX + offset + 0x1f0, 0x1b0b0);
            put(MUX + offset, 0x15);
        }

        put(SPI + 0x10, 0x302);
        delay_us(2);
        put(SPI + 0x10, 0);
        put(SPI + 0x18, 0);
        idle();
        edma::route_channel(RX, 13, false);
        edma::route_channel(TX, 14, false);
        put(0xe000_e280, 1 << 8);
        // Only a few register writes here, no parsing or waits. Service the
        // trailing edge even during an unusually long block of audio.
        crate::hal::nvic_enable_irq(8, 1, 0);
        // GPIO_SD_B0_00..03. Leave encoder and SAI pins alone.
        for (pad, select, daisy) in [
            (0x1bc, 0x4f0, 1),
            (0x1c0, 0x4ec, 0),
            (0x1c4, 0x4f8, 1),
            (0x1c8, 0x4f4, 1),
        ] {
            put(MUX + select, daisy);
            put(MUX + pad + 0x1f0, 0x1b0b0);
            put(MUX + pad, 4);
        }
    }
}

// Stock 1.1.1 completion at 0x5d0c. Keep READY high at the end of TX.
// Clear TRIGGER first so the module sees the end of RX before READY falls.
unsafe fn release(receiving: bool) {
    unsafe {
        put(SPI + 0x1c, 0);
        put(GPIO2 + 0x88, TRIGGER);
        if receiving {
            put(GPIO2 + 0x88, READY);
        }
        dsb();
    }
}

#[cfg_attr(target_os = "none", unsafe(link_section = ".text.itcm_irq"))]
pub unsafe extern "C" fn irq() {
    unsafe {
        edma::clear_interrupt(RX);
        edma::clear_interrupt(TX);
        // Ignore a pending interrupt after timeout or rearming a new frame.
        if edma::channel_done(RX) {
            release(READING.load(Acquire));
            IRQS.fetch_add(1, Relaxed);
            COMPLETE.store(true, Release);
        }
        dsb();
    }
}

// BYTE_SWAP selects the high byte lane of TDR/RDR for 8-bit transfers.
unsafe fn arm(receiving: bool) {
    unsafe {
        let common = Tcd {
            nbytes_mloffno: 1,
            citer_elinkno: LEN as u16,
            biter_elinkno: LEN as u16,
            csr: Tcd::CSR_DREQ,
            ..Tcd::default()
        };
        let rx = Tcd {
            saddr: (SPI + 0x77) as u32,
            daddr: addr_of_mut!(INPUT.0) as u32,
            doff: 1,
            csr: Tcd::CSR_DREQ | Tcd::CSR_INTMAJOR,
            ..common
        };
        let tx = Tcd {
            saddr: addr_of_mut!(OUTPUT.0) as u32,
            soff: 1,
            daddr: (SPI + 0x67) as u32,
            ..common
        };
        put(SPI + 0x58, 4);
        put(SPI + 0x10, 0);
        put(SPI + 0x24, 0); // 1.1.1 leaves OUTCFG clear in both directions
        put(SPI + 0x10, 1);
        put(SPI + 0x10, 0x301);
        put(SPI + 0x14, 0x0100_3f03);
        put(SPI + 0x60, 0xc040_0007); // CPOL=CPHA=1, BYSW, 8 bits
        edma::write_tcd(RX, &rx);
        edma::write_tcd(TX, &tx);
        dsb();
        READING.store(receiving, Release);
        COMPLETE.store(false, Release);
        edma::enable_request(RX);
        edma::enable_request(TX);
        put(SPI + 0x1c, 3);
        dsb();
        put(GPIO2 + 0x84, TRIGGER);
    }
}

/// Return whether the module reports an audio connection. The caller controls
/// the mix separately. Pass timestamp-stripped short messages to the player's
/// dedicated BLE parser while enabled. Deliver complete SysEx separately.
/// Neither callback may access the radio state or initiate a transmission.
///
/// # Safety
/// GP-180 only, in the single foreground loop after clocks, RAM, GPIO, LCD
/// and DMA startup. Reserve LPSPI1 and eDMA channels 8 and 24 for this module.
pub unsafe fn poll(
    ms: u32,
    enabled: bool,
    mut midi: impl FnMut(u8),
    mut sysex: impl FnMut(&[u8]),
) -> bool {
    unsafe {
        let bus = &mut *addr_of_mut!(BUS);
        let link = &mut *addr_of_mut!(LINK);
        if !bus.initialized {
            if !enabled {
                return false;
            }
            init();
            link.init_defaults();
            bus.initialized = true;
        }

        if bus.active {
            let elapsed = ms.wrapping_sub(bus.started);
            let failed = edma::err_mask() & DMA_MASK != 0;
            let done = (COMPLETE.load(Acquire) || edma::channel_done(RX)) && !failed;
            if !done
                && !failed
                && elapsed < 50
                && (elapsed < 20 || edma::channel_citer(RX) != LEN as u16)
            {
                return enabled && link.bt_audio_connected;
            }
            if !done {
                if failed {
                    bus.counts.dma += 1;
                } else if bus.receiving {
                    bus.counts.rx_timeout += 1;
                } else {
                    bus.counts.tx_timeout += 1;
                }
                release(true);
            } else if !COMPLETE.load(Acquire) {
                // DONE may become visible just before the NVIC dispatch.
                release(bus.receiving);
            }
            if get(SPI + 0x14) & 0x1800 != 0 {
                bus.counts.fifo += 1;
            }
            idle();
            bus.active = false;
            if failed {
                put(0x400e_802c, DMA_MASK); // W1C only these channels
            }
            if done && bus.receiving {
                let rx = &*addr_of_mut!(INPUT.0);
                // A transfer may have started before the user turned BT off.
                let length = usize::from(u16::from_le_bytes([rx[0], rx[1]]));
                if !(8..=LEN - 2).contains(&length) || rx[2] != 0x7f {
                    bus.counts.invalid += 1;
                    bus.counts.last_bad = u32::from_le_bytes([rx[0], rx[1], rx[2], rx[3]]);
                }
                let connected = link.ble_status >= 4;
                if !link.on_rx_dma_frame_raw_for(
                    Device::Gp180,
                    rx,
                    |b| {
                        if enabled {
                            midi(b);
                        }
                    },
                    |frame| {
                        if enabled {
                            sysex(frame);
                        }
                    },
                ) {
                    bus.counts.rejected += 1;
                }
                if !enabled || (connected && link.ble_status < 4) {
                    link.reset_gp180_midi();
                }
            }
            // The next poll is in the same panel interval.
            return enabled && link.bt_audio_connected;
        }

        if enabled != link.bt_enabled {
            if !enabled {
                link.reset_gp180_midi();
            }
            if link.link_up {
                link.set_bt_enabled(enabled);
            } else {
                // The boot handshake must precede any radio commands.
                link.bt_enabled = enabled;
            }
        }
        if !enabled && !link.link_up {
            put(GPIO2 + 0x88, READY | TRIGGER);
            return false;
        }
        let tick = ms.wrapping_sub(bus.last_tick) >= 10;
        if tick {
            link.tick_10ms_for(ms, Device::Gp180);
            bus.last_tick = ms;
        }
        let connected = enabled && link.bt_audio_connected;
        if !link.has_pending_tx() && get(GPIO1 + 8) & REQUEST != 0 {
            if link.is_idle_off() {
                put(GPIO2 + 0x88, READY);
                return false;
            }
            // Restore READY at millisecond cadence, independent of the
            // protocol timers. Check a low REQUEST on every service pass.
            if bus.last_poll == ms {
                return connected;
            }
        }
        bus.last_poll = ms;
        put(GPIO2 + 0x84, READY);
        dsb();
        let receiving = get(GPIO1 + 8) & REQUEST == 0;
        let tx = &mut *addr_of_mut!(OUTPUT.0);
        if receiving {
            tx.fill(0);
        } else if !link.poll_next_tx_frame(ms, tx) {
            return connected;
        } else if tx[0] == 8 && tx[4..7] == [0, 0, 0] {
            bus.counts.ack += 1;
        }
        bus.active = true;
        bus.receiving = receiving;
        bus.started = ms;
        arm(receiving);
        connected
    }
}

/// Diagnostic counters only. Never enable or reconfigure the radio from USB.
pub unsafe fn status() -> [u8; 32] {
    unsafe {
        if !BUS.initialized {
            return [0; 32];
        }
        let link = &*core::ptr::addr_of!(LINK);
        link.bt_diag_bytes(get(GPIO1 + 8) & REQUEST != 0, 0, 0)
    }
}

/// Foreground diagnostic snapshot. Never touches the command queues.
pub unsafe fn counters() -> [u32; 11] {
    unsafe {
        let link = &*core::ptr::addr_of!(LINK);
        let c = &*core::ptr::addr_of!(BUS.counts);
        [
            IRQS.load(Relaxed),
            link.rx_frames,
            link.tx_frames,
            c.rx_timeout,
            c.tx_timeout,
            c.dma,
            c.fifo,
            c.invalid,
            c.rejected,
            c.last_bad,
            c.ack,
        ]
    }
}

/// SYS 6 is independent of the audio route. On the GP-180 the stock
/// transmitter waits for state >= 4. Advertising alone is insufficient.
/// Foreground only, never call from within poll callbacks.
pub unsafe fn connected() -> bool {
    unsafe { BUS.initialized && LINK.link_up && LINK.bt_enabled && LINK.ble_status >= 4 }
}

/// Enqueue without waiting for the SPI handshake or radio transmission.
/// Foreground only, with no other borrow of LINK or BUS.
pub unsafe fn send(msg: &[u8]) {
    unsafe {
        if !connected() {
            return;
        }
        let link = &mut *addr_of_mut!(LINK);
        let c = &mut *addr_of_mut!(BUS.counts);
        let counter = if !link.queue_ble_midi_tx(msg) {
            &mut c.rejected_tx
        } else if msg.first() == Some(&0xf0) {
            &mut c.sysex
        } else {
            &mut c.short
        };
        *counter = counter.wrapping_add(1);
    }
}

pub unsafe fn midi_stats() -> [u32; 6] {
    unsafe {
        let c = &*core::ptr::addr_of!(BUS.counts);
        [
            c.short,
            c.sysex,
            c.rejected_tx,
            LINK.tx_rmt_packets,
            LINK.rx_data_acks.into(),
            LINK.rx_resends.into(),
        ]
    }
}
