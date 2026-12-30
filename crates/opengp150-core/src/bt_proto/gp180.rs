// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 JieLi radio commands and BLE MIDI transport.

use super::*;
use crate::Device;

impl BtLinkState {
    /// Discard the previous GP-180 session without cancelling radio
    /// setup, transport ACKs or other system messages.
    pub fn reset_gp180_midi(&mut self) {
        self.ble_midi = BleMidiParser::new();
        self.ble_tx_head = 0;
        self.ble_tx_tail = 0;
        self.ble_tx_count = 0;
        self.active_midi_channel = RMT_TRSMIT;
        self.active_midi_cmd = 2;
        if self.tx_msg_len >= 12 && self.tx_msg_buf[5] == RMT_TRSMIT {
            self.tx_msg_len = 0;
            self.tx_waiting_ack = false;
        }
    }

    /// Both pedals use the same JieLi protocol with model-specific names.
    pub fn tick_10ms_for(&mut self, now_ms: u32, board: Device) {
        match board {
            Device::Gp150 => self.tick_10ms(now_ms),
            Device::Gp180 => self.tick_named(now_ms, b"GP-180 Audio", b"GP-180 BLE"),
        }
    }

    /// GP-180 1.1.1 has distinct RMT acknowledgements for status and MIDI.
    /// Keep the legacy GP-150 entry point unchanged.
    pub fn on_rx_dma_frame_raw_for<FByte, FSysex>(
        &mut self,
        board: Device,
        dma_frame: &[u8; LPSPI1_DMA_FRAME_LEN],
        on_midi_byte: FByte,
        on_sysex: FSysex,
    ) -> bool
    where
        FByte: FnMut(u8),
        FSysex: FnMut(&[u8]),
    {
        match board {
            Device::Gp150 => self.on_rx_dma_frame_raw(dma_frame, on_midi_byte, on_sysex),
            Device::Gp180 => self.receive_dma::<true>(dma_frame, on_midi_byte, on_sysex),
        }
    }

    pub(super) fn receive_gp180_midi(
        &mut self,
        channel: u8,
        cmd: u16,
        body_len: usize,
        on_midi_byte: impl FnMut(u8),
        on_sysex: impl FnMut(&[u8]),
    ) -> bool {
        // 4/2 carries raw serial MIDI, 5/1 and 5/2 can include BLE timestamps.
        // 4/1 is a different data stream and must never select a TX channel.
        if !matches!((channel, cmd), (RMT_TRSMIT, 2) | (RMT_MIDI, 1 | 2)) {
            return true;
        }
        let payload = &self.rx_decomp_buf[4..body_len];
        let Some((len, bytes)) = payload.split_first_chunk::<4>() else {
            return false;
        };
        let n = u32::from_le_bytes(*len) as usize;
        if n == 0 || n > bytes.len() {
            return false;
        }
        self.ble_midi
            .feed::<true>(&bytes[..n], channel == RMT_TRSMIT, on_midi_byte, on_sysex);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn gp180_status_and_midi_ack() {
        for flags in [1, 2, 0x71] {
            for (ch, cmd) in [(1, 3), (1, 6), (1, 11), (4, 2), (5, 1), (5, 2)] {
                let mut link = BtLinkState::new();
                let mut frame = [0u8; LPSPI1_DMA_FRAME_LEN];
                let mut w = [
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
    fn every_timestamp_delivers_just_the_expected_cc() {
        let mut out = Vec::new();
        for t in 0..8192u16 {
            // Fresh state ensures running status cannot hide a dropped 0xB0.
            let mut parser = BleMidiParser::new();
            let header = 0x80 | (t >> 7) as u8;
            let low = 0x80 | (t as u8 & 0x7F);
            out.clear();
            parser.feed::<true>(
                &[header, low, 0xB0, 102, 4],
                false,
                |b| out.push(b),
                |_| panic!("unexpected SysEx"),
            );
            assert_eq!(out, [0xB0, 102, 4], "timestamp {t}");
        }
    }

    #[test]
    fn real_time_events_survive_timestamps_and_running_status() {
        let mut parser = BleMidiParser::new();
        let mut out = Vec::new();
        parser.feed::<true>(
            &[
                0xBF, 0xF8, 0xB0, 20, 0xF8, 10, // Clock inside a CC
                0xFA, 21, 11, // running status
                0xFB, 0xFA, // timestamp and Start
                0xFC, 0xC0, 2, // Program Change
                0xFF, 0xFC, // timestamp and Stop
            ],
            false,
            |b| out.push(b),
            |_| panic!("unexpected SysEx"),
        );
        assert_eq!(out, [0xB0, 20, 0xF8, 10, 21, 11, 0xFA, 0xC0, 2, 0xFC]);
        out.clear();
        parser.feed::<true>(&[0xB0, 102, 0xF8, 4], false, |b| out.push(b), |_| {});
        assert_eq!(out, [0xB0, 102, 0xF8, 4]);
    }

    #[test]
    fn sysex_timestamps_do_not_inject_real_time_events() {
        let mut parser = BleMidiParser::new();
        let mut out = Vec::new();
        let mut sysex = Vec::new();
        parser.feed::<true>(
            &[0x80, 0xF9, 0xF0, 0x7D, 0xFA, 0xF8, 1],
            false,
            |b| out.push(b),
            |_| panic!("premature EOX"),
        );
        parser.feed::<true>(
            &[0x80, 2, 0xFF, 0xF7, 0xFF, 0xC0, 1],
            false,
            |b| out.push(b),
            |s| sysex.extend_from_slice(s),
        );
        assert_eq!(sysex, [0xF0, 0x7D, 1, 2, 0xF7]);
        assert_eq!(out, [0xF8, 0xC0, 1]);
    }
}
