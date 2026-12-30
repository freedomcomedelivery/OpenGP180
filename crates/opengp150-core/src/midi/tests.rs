// SPDX-License-Identifier: GPL-3.0-only
use super::*;

#[test]
fn short_feedback_round_trips_with_exact_wire_lengths() {
    use MidiMessage::*;
    for ch in 0..16 {
        for (message, size) in [
            (ProgramChange { ch, pgm: 127 }, 2),
            (ControlChange { ch, cc: 32, val: 1 }, 3),
            (ChannelPressure { ch, pressure: 60 }, 2),
            (PitchBend { ch, val14: 0x3fff }, 3),
            (
                NoteOn {
                    ch,
                    note: 1,
                    vel: 88,
                },
                3,
            ),
            (
                NoteOff {
                    ch,
                    note: 1,
                    vel: 0,
                },
                3,
            ),
            (Clock, 1),
            (Start, 1),
            (Continue, 1),
            (Stop, 1),
        ] {
            let (wire, len) = message.wire_bytes();
            assert_eq!(len, size);
            let mut parser = MidiByteParser::new();
            let mut events = wire[..len as usize]
                .iter()
                .filter_map(|&b| parser.feed_byte(b));
            assert_eq!(events.next(), Some(message));
            assert_eq!(events.next(), None);
        }
    }
}

#[test]
fn usb_interleaves_clock_with_channel_and_sysex_messages() {
    use MidiEvent::*;
    let mut input = UsbMidiInput::new();
    let mut buf = [0; 11];
    for b in [0xb4, 7] {
        assert_eq!(input.feed(b, &mut buf), None);
    }
    assert_eq!(
        input.feed(0xf8, &mut buf),
        Some(Message(MidiMessage::Clock))
    );
    assert_eq!(
        input.feed(88, &mut buf),
        Some(Message(MidiMessage::ControlChange {
            ch: 4,
            cc: 7,
            val: 88
        }))
    );
    for b in [0xf0, 0x7d, b'G', b'P', 1] {
        assert_eq!(input.feed(b, &mut buf), None);
    }
    assert_eq!(
        input.feed(0xfa, &mut buf),
        Some(Message(MidiMessage::Start))
    );
    assert_eq!(
        input.feed(0xf7, &mut buf),
        Some(SysEx(&[0xf0, 0x7d, b'G', b'P', 1, 0xf7]))
    );
    // No running status from the previous CC may escape through SysEx.
    for b in [7, 127] {
        assert_eq!(input.feed(b, &mut buf), None);
    }
}

#[test]
fn usb_rejects_overflow_and_accepts_an_exact_fit_after_resync() {
    let mut input = UsbMidiInput::new();
    let mut buf = [0; 3];
    for b in [0xf0, 1, 2, 0xf7, 0xf0, 3, 0xf0, 4] {
        assert_eq!(input.feed(b, &mut buf), None);
    }
    assert_eq!(
        input.feed(0xf7, &mut buf),
        Some(MidiEvent::SysEx(&[0xf0, 4, 0xf7]))
    );
    for b in [0xf0, 1, 0xc3] {
        assert_eq!(input.feed(b, &mut buf), None);
    }
    assert_eq!(
        input.feed(1, &mut buf),
        Some(MidiEvent::Message(MidiMessage::ProgramChange {
            ch: 3,
            pgm: 1
        }))
    );
    for b in [0xf0, 4, 0xf7] {
        assert_eq!(input.feed(b, &mut []), None);
    }
}

#[test]
fn ble_short_events_share_running_status_and_ignore_realtime() {
    use crate::bt_proto::{BleMidiParser, BleMidiShortEvent::*};
    let mut parser = BleMidiParser::new();
    let mut events = alloc::vec::Vec::new();
    parser.feed_bytes_raw(&[0xb1, 7, 50], |_| {}, |_| unreachable!());
    parser.feed_bytes(&[64, 127], |event| events.push(event), |_| unreachable!());
    parser.feed_bytes(&[0xb1, 20], |event| events.push(event), |_| unreachable!());
    parser.feed_bytes(
        &[0xf8, 3, 0xc1, 2],
        |event| events.push(event),
        |_| unreachable!(),
    );
    assert_eq!(
        events,
        [
            ControlChange(64, 127),
            ControlChange(20, 3),
            ProgramChange(2)
        ]
    );
    parser.feed_bytes(
        &[0xf0, 0x7d, 0xf7],
        |_| unreachable!(),
        |frame| assert_eq!(frame, [0xf0, 0x7d, 0xf7]),
    );
    parser.feed_bytes(&[1], |_| unreachable!(), |_| unreachable!());
}

#[cfg(feature = "gp180-board")]
#[test]
fn d5_preserves_controller_numbers_ranges_and_feedback() {
    use super::d5::Control;
    assert!(Control::feedback_ids(true).eq([7, 64]));
    for cc in 0..=127 {
        let known = matches!(cc, 7 | 20..=33 | 40..=64 | 70..=79 | 81..=91 | 93);
        assert_eq!(Control::from_cc(cc).is_some(), known);
        for val in 0..=127 {
            let decoded = Control::decode(cc, val);
            let valid = known
                && match cc {
                    32 => val < 100,
                    52..=63 => val < 12,
                    _ => true,
                };
            assert_eq!(decoded.is_some(), valid);
            if let Some((control, value)) = decoded {
                assert_eq!(Control::decode(cc, control.encode(value)), decoded);
            }
        }
    }
}
