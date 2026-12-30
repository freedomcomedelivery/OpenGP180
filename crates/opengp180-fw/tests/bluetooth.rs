// SPDX-License-Identifier: GPL-3.0-only
//! Offline test of gp180_bt.rs with the actual EDMA descriptors and protocol.
//! Run scripts/gp180.sh check. The host never maps MMIO or opens a device.
//! A mock JieLi supplies complete frames and synthetic RX DMA completion.
//! This checks requests, packet contents and timeout handling. It cannot
//! establish SPI timing, radio pairing, SAI slot alignment or audio quality.

#![allow(dead_code, unused_unsafe)]
mod hal {
    use std::{cell::RefCell, collections::BTreeMap};
    thread_local! { static REGS: RefCell<BTreeMap<usize,u32>> = const{RefCell::new(BTreeMap::new())};}
    pub const DMAMUX_BASE: usize = 0x400ec000;
    pub const EDMA_BASE: usize = 0x400e8000;
    pub fn dsb() {}
    pub fn nvic_enable_irq(irq: u8, pri: u8, sub: u8) {
        assert_eq!((irq, pri, sub), (8, 1, 0));
    }
    pub fn count() -> usize {
        REGS.with_borrow(|m| m.len())
    }
    pub fn mmio_read32(a: usize) -> u32 {
        REGS.with_borrow(|m| m.get(&a).copied().unwrap_or(0))
    }
    pub fn reg(a: usize) -> Option<u32> {
        REGS.with_borrow(|m| m.get(&a).copied())
    }
    pub fn mmio_write32(a: usize, v: u32) {
        REGS.with_borrow_mut(|m| {
            // Model write-one-to-clear and GPIO data aliases.
            match a {
                0x40394014 => *m.entry(a).or_default() &= !v,
                0x401bc084 => *m.entry(0x401bc000).or_default() |= v,
                0x401bc088 => *m.entry(0x401bc000).or_default() &= !v,
                _ => {}
            }
            if a != 0x40394014 {
                m.insert(a, v);
            }
        });
    }
    pub fn mmio_modify32(a: usize, f: impl FnOnce(u32) -> u32) {
        mmio_write32(a, f(mmio_read32(a)))
    }
    pub fn mmio_write16(a: usize, v: u16) {
        let n = (a & 2) * 8;
        mmio_modify32(a & !3, |x| x & !(0xffff << n) | ((v as u32) << n))
    }
    pub fn mmio_write8(a: usize, v: u8) {
        mmio_write32(a, v as u32);
    }
}
mod gp180_board {
    pub use super::hal::{mmio_read32 as get, mmio_write32 as put};
    pub fn mask(a: usize, clear: u32, set: u32) {
        put(a, get(a) & !clear | set)
    }
    pub fn delay_us(_: u32) {}
}
#[path = "../../opengp150-fw/src/edma.rs"]
mod edma;
mod bt {
    include!("../src/gp180_bt.rs");

    #[test]
    fn gp180_status_and_midi_ack() {
        use opengp150_core::{
            bt_proto::{build_data_ack_wire, pack_spi_dma_frame},
            crc8,
        };
        for flags in [1, 2, 0x71] {
            for (ch, cmd) in [(1, 3), (1, 6), (1, 11), (4, 2), (5, 1), (5, 2)] {
                let mut link = BtLinkState::new();
                let mut frame = [0u8; LEN];
                let mut w = vec![
                    0x7f, 0, 15, 0, 0, 0, 7, 1, 1, 0, 11, 0, flags, ch, cmd, 0, 3, 0, 0, 0, 0xb0,
                    102, 1,
                ];
                w[9] = crc8(&w[12..]);
                w[1] = crc8(&w[2..]) & 0x7f;
                pack_spi_dma_frame(&w, &mut frame);
                let mut stream = Vec::new();
                assert!(link.on_rx_dma_frame_raw_for(
                    Device::Gp180,
                    &frame,
                    |b| stream.push(b),
                    |_| {}
                ));
                assert!(link.poll_next_tx_frame(1, &mut frame));
                assert_eq!(&frame[2..10], &build_data_ack_wire(7));
                if ch == 1 {
                    assert!(stream.is_empty());
                    // Audio connect queues a microphone setup, never a status ACK.
                    if link.poll_next_tx_frame(2, &mut frame) {
                        assert_eq!(&frame[14..18], &[1, 1, 0x1d, 0]);
                    }
                } else {
                    assert_eq!(stream, [0xb0, 102, 1]);
                    if flags != 2 {
                        assert!(link.poll_next_tx_frame(2, &mut frame));
                        assert_eq!(&frame[14..18], &[9, ch, cmd, 0]);
                    }
                }
                assert!(!link.poll_next_tx_frame(3, &mut frame));
            }
        }
    }

    #[test]
    fn power_handshake_names_and_timeout() {
        use super::hal::count;
        use opengp150_core::bt_proto::{
            build_data_ack_wire, build_handshake_wire, pack_spi_dma_frame,
        };
        let rx = 0x400e9000 + 24 * 32;
        let tx = 0x400e9000 + 8 * 32;
        let received = std::cell::RefCell::new(Vec::new());
        let sysex = std::cell::RefCell::new(Vec::new());
        let poll = |ms, enable| unsafe {
            self::poll(
                ms,
                enable,
                |b| received.borrow_mut().push(b),
                |s| sysex.borrow_mut().extend_from_slice(s),
            )
        };
        let done = |ms, enable| unsafe {
            assert_eq!(get(rx + 0x1c) & 0xffff, 0x0a);
            put(rx + 0x1c, 0x80);
            irq();
            assert_eq!(get(SPI + 0x1c), 0);
            assert_eq!(
                get(GPIO2 + 0x88),
                if BUS.receiving { READY } else { TRIGGER }
            );
            assert_eq!(
                get(GPIO2) & (READY | TRIGGER),
                if BUS.receiving { 0 } else { READY }
            );
            assert!(COMPLETE.load(Acquire));
            poll(ms, enable)
        };
        let host = |ms, w: &[u8], enable| unsafe {
            put(GPIO1 + 8, 0);
            poll(ms, enable);
            assert!(BUS.active && BUS.receiving);
            pack_spi_dma_frame(w, &mut *addr_of_mut!(INPUT.0));
            done(ms + 1, enable);
            put(GPIO1 + 8, REQUEST);
        };
        unsafe {
            poll(0, false);
            assert_eq!(count(), 0);
            put(GPIO1 + 8, REQUEST);
            poll(159, true);
            assert_eq!(get(0x400ec060), 0x8000000d);
            assert_eq!(get(0x400ec020), 0x8000000e);
            assert_eq!(get(rx), 0x40394077);
            assert_eq!(get(tx + 16), 0x40394067);
            assert_eq!(edma::channel_citer(RX), 172);
            assert_eq!(edma::channel_citer(TX), 172);
            assert_eq!(get(SPI + 0x60), 0xc0400007);
            for i in [0x1cc, 0x1d0, 0x1b4, 0x1b8] {
                assert_eq!(super::hal::reg(MUX + i), None);
                assert_eq!(super::hal::reg(MUX + i + 0x1f0), None);
            }
            for (pad, daisy, sel) in [
                (0x1bc, 0x4f0, 1),
                (0x1c0, 0x4ec, 0),
                (0x1c4, 0x4f8, 1),
                (0x1c8, 0x4f4, 1),
            ] {
                assert_eq!(get(MUX + pad), 4);
                assert_eq!(get(MUX + pad + 0x1f0), 0x1b0b0);
                assert_eq!(super::hal::reg(MUX + daisy), Some(sel));
            }
            assert!(BUS.active && !BUS.receiving);
            let frame = OUTPUT.0;
            assert_eq!(&frame[2..10], &build_handshake_wire(1, 3));
            done(160, true);
            host(161, &build_handshake_wire(2, 3), true);
            assert!(LINK.link_up);
            let mut packets = Vec::new();
            for i in 0..8 {
                let t = 200 + i * 40;
                let enable = i < 6;
                poll(t, enable);
                assert!(BUS.active && !BUS.receiving);
                let frame = OUTPUT.0;
                packets.push(frame[10..(frame[0] as usize + 2)].to_vec());
                done(t + 1, enable);
                host(t + 2, &build_data_ack_wire(frame[8]), enable);
            }
            assert!(packets[2].windows(12).any(|b| b == b"GP-180 Audio"));
            assert!(packets[3].windows(10).any(|b| b == b"GP-180 BLE"));
            for (k, command, on) in [(4, 1, 1), (5, 7, 1), (6, 1, 0), (7, 7, 0)] {
                assert_eq!(&packets[k][6..], &[command, 0, on, 0]);
            }
            assert!(!LINK.bt_enabled);
            poll(600, true);
            assert!(BUS.active);
            poll(659, true);
            assert!(!BUS.active);
            assert_eq!(get(SPI + 0x1c), 0);
            assert_eq!(get(GPIO2) & (READY | TRIGGER), 0);
            println!("PASS off/handshake/names/enable/disable/timeout, no encoder mux changes");

            // A single RMT MIDI frame with timestamps, PC, CC, and a complete
            // SysEx. Route it through RX DMA, never straight to the parser.
            use opengp150_core::{bt_proto::enc14, crc8, dataxfer::RMT_MIDI};
            let ble = [
                0x80, 0x81, 0xc0, 2, 0x82, 0xb0, 7, 68, 0x83, 0xf0, 0x7d, 0x47, 0x50, 5, 0x84, 0xf7,
            ];
            let [lo, hi] = enc14(12 + ble.len());
            let mut msg = vec![0x7f, 0, lo, hi, 0, 0, 6, 1, 1, 0];
            msg.extend_from_slice(&((8 + ble.len()) as u16).to_le_bytes());
            msg.extend_from_slice(&[0, RMT_MIDI, 1, 0]);
            msg.extend_from_slice(&(ble.len() as u32).to_le_bytes());
            msg.extend_from_slice(&ble);
            msg[9] = crc8(&msg[12..]);
            msg[1] = crc8(&msg[2..]) & 0x7f;
            host(670, &msg, true);
            assert_eq!(received.take(), [0xc0, 2, 0xb0, 7, 68]);
            assert_eq!(sysex.take(), [0xf0, 0x7d, 0x47, 0x50, 5, 0xf7]);
            msg[1] ^= 1;
            host(680, &msg, true);
            assert!(received.borrow().is_empty() && sysex.borrow().is_empty());
            msg[1] ^= 1;
            put(GPIO1 + 8, 0);
            poll(690, true);
            assert!(BUS.active && BUS.receiving);
            pack_spi_dma_frame(&msg, &mut *addr_of_mut!(INPUT.0));
            done(691, false);
            assert!(received.borrow().is_empty() && sysex.borrow().is_empty());
            let c = counters();
            assert!(c[0] >= 20 && c[1] > 0 && c[2] > 0);
            assert_eq!(&c[3..9], &[0, 1, 0, 0, 0, 1]);
            assert_eq!(get(SPI + 0x24), 0);
            println!("PASS real IRQ8 and ordered handshake, timeout and CRC accounting");
            println!("PASS BLE MIDI PC/CC and isolated SysEx, CRC and radio-off guards");
        }
    }
    #[test]
    fn gp180_duplex_multiframe_order_and_session_reset() {
        use opengp150_core::bt_proto::{build_data_ack_wire, pack_spi_dma_frame};
        let mut sender = BtLinkState::new();
        let mut receiver = BtLinkState::new();
        let mut frame = [0; LEN];
        let mut buf = [0; LEN];
        let mut long = [0; 276];
        long[..5].copy_from_slice(&[0xf0, 0x7d, b'G', b'P', 35]);
        for (i, v) in long[5..275].iter_mut().enumerate() {
            *v = (i & 127) as u8;
        }
        long[275] = 0xf7;
        assert!(sender.queue_ble_midi_tx(&long));
        assert!(sender.queue_ble_midi_tx(&[0xc0, 1]));
        assert!(!sender.queue_ble_midi_tx(&[0; 277]));
        let mut messages = Vec::new();
        let mut midi = Vec::new();
        for i in 0..2 {
            assert!(sender.poll_next_tx_frame(i, &mut frame));
            assert_eq!(frame[8], 1);
            if i == 0 {
                assert_eq!(frame[9], 1);
                assert_eq!(&frame[14..22], &[0, 4, 2, 0, 20, 1, 0, 0]);
            } else {
                assert_eq!(frame[9], 2);
                assert_eq!(&frame[6..8], &[34, 1]);
            }
            assert!(receiver.on_rx_dma_frame_raw_for(
                Device::Gp180,
                &frame,
                |b| midi.push(b),
                |m| messages.push(m.to_vec())
            ));
            assert_eq!(messages.len(), i as usize);
            pack_spi_dma_frame(&build_data_ack_wire(7), &mut buf);
            assert!(sender.on_rx_dma_frame_raw_for(
                Device::Gp180,
                &buf,
                |_| panic!(),
                |_| panic!()
            ));
        }
        assert_eq!(messages, [long]);
        assert_eq!(midi, [0xf0]);
        assert!(!sender.poll_next_tx_frame(2, &mut frame));
        assert!(receiver.poll_next_tx_frame(3, &mut buf));
        assert!(sender.on_rx_dma_frame_raw_for(Device::Gp180, &buf, |_| panic!(), |_| panic!()));
        assert!(sender.poll_next_tx_frame(4, &mut frame));
        assert_eq!(&frame[14..24], &[0, 4, 2, 0, 2, 0, 0, 0, 0xc0, 1]);
        assert_eq!(sender.rx_data_acks, 1);
        assert!(sender.queue_ble_midi_tx(&long));
        sender.reset_gp180_midi();
        assert!(!sender.has_pending_tx());
        // Initial radio setup still runs. The old PC must not be retried.
        sender.tick_10ms_for(500, Device::Gp180);
        assert!(sender.poll_next_tx_frame(500, &mut frame));
        assert_eq!(frame[15], 1);
    }

    #[test]
    fn gp180_serial_sysex_crosses_rmt_packets() {
        use opengp150_core::bt_proto::{build_data_ack_wire, pack_spi_dma_frame};
        let mut sender = BtLinkState::new();
        let mut receiver = BtLinkState::new();
        let mut frame = [0; LEN];
        let mut midi = Vec::new();
        let mut messages = Vec::new();
        for part in [
            &[0xf0, 0x7d, 0x47][..],
            &[0x50, 35, 0xf8, 7],
            &[8, 0xf7],
            &[0xf0, 0x7d, 1],
            &[0xb0, 102, 5],
            &[0xf0, 0x7e],
            &[0x7f, 6, 1, 0xf7],
        ] {
            assert!(sender.queue_ble_midi_tx(part));
            assert!(sender.poll_next_tx_frame(5, &mut frame));
            assert!(receiver.on_rx_dma_frame_raw_for(
                Device::Gp180,
                &frame,
                |b| midi.push(b),
                |m| messages.push(m.to_vec())
            ));
            if part == [0xf0, 0x7e] {
                receiver.reset_gp180_midi();
            }
            pack_spi_dma_frame(&build_data_ack_wire(frame[8]), &mut frame);
            assert!(sender.on_rx_dma_frame_raw_for(
                Device::Gp180,
                &frame,
                |_| panic!(),
                |_| panic!()
            ));
        }
        assert_eq!(messages, [vec![0xf0, 0x7d, 0x47, 0x50, 35, 7, 8, 0xf7]]);
        assert_eq!(&midi[..6], &[0xf0, 0xf8, 0xf0, 0xb0, 102, 5]);
    }
}
