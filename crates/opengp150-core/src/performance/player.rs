// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 editing, independent working copies, and versioned save records.
use crate::{
    midi::{
        MidiByteParser, MidiEvent, MidiMessage, MidiTransport, UsbMidiInput, channel_matches,
        d5::{Control, packed},
        transport_allowed,
    },
    panel::Output,
};

pub use crate::midi::d5::SNAP;
pub const LEVEL: u8 = 11;
pub const COUNT: usize = crate::BLOCK_COUNT;
// Keep the C2 physical keys and MIDI CC mapping. The 12 display positions
// are independent of the physical button and OpenGP file slot numbers.
pub const DEFAULT_ORDER: [u8; COUNT] = [0, 1, 2, 3, SNAP, 4, 5, 6, 7, 8, 9, LEVEL];
pub const MASK: u16 = (1 << COUNT) - 1;
const OLD_RECORD: usize = 108;
const V2: usize = OLD_RECORD + 3 * COUNT * 2;
pub const PATCH_BYTES: usize = 52;
pub const BANKS: usize = 33;
pub const SLOTS: usize = BANKS * 3;
const _: () = assert!(SLOTS <= 127 && SLOTS == crate::PRESET_SLOT_MAX as usize);
// Preserve the 492-byte ODP3 payload. Later banks keep their MIDI projection
// next to each full graph instead of rewriting all 99 patches on every save.
const ROOT_BANKS: usize = 3;
pub(super) const INLINE: usize = ROOT_BANKS * 3;
pub const RECORD: usize = V2 + (ROOT_BANKS - 1) * 3 * PATCH_BYTES;
pub type Bank = [Patch; 3];
pub const LOCAL: [[u8; COUNT]; 2] = [
    [50, 50, 50, 50, 50, 50, 50, 50, 100, 50, 50, 50],
    [50, 50, 100, 50, 50, 100, 50, 50, 50, 50, 50, 50],
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub enabled: u16,
    pub params: [u8; COUNT],
    pub local: [[u8; COUNT]; 2],
    pub order: [u8; COUNT],
    pub profile: u8,
    pub output: u8,
}
impl Patch {
    const fn new(enabled: u16, params: [u8; COUNT]) -> Self {
        Self {
            enabled,
            params,
            local: LOCAL,
            order: DEFAULT_ORDER,
            profile: 0,
            output: 50,
        }
    }
    pub fn position(&self, id: u8) -> usize {
        self.order.iter().position(|&v| v == id).unwrap_or(0)
    }
    fn move_to(&mut self, id: u8, pos: usize) {
        let old = self.position(id);
        crate::move_block_in_order(&mut self.order, old, pos);
    }
    fn encode(&self, out: &mut [u8]) {
        out[..2].copy_from_slice(&self.enabled.to_le_bytes());
        out[2..14].copy_from_slice(&self.params);
        out[14..26].copy_from_slice(&self.order);
        out[26] = self.profile;
        out[27] = self.output;
    }
    // The D5 MIDI-safe encoding, also used for the two additional banks
    // in ODP3. The original ODP1/2 mask in NOR remains little-endian u16.
    pub fn write_midi(&self, dst: &mut [u8]) {
        self.encode(dst);
        dst[0] = (self.enabled & 127) as u8;
        dst[1] = (self.enabled >> 7) as u8;
        dst[28..PATCH_BYTES].copy_from_slice(self.local.as_flattened());
    }
    pub fn from_midi(src: &[u8]) -> Option<Self> {
        if src.len() != PATCH_BYTES || src[0] > 127 || src[1] > 31 {
            return None;
        }
        let mask = src[0] as u16 | (src[1] as u16) << 7;
        let mut header = [0; 28];
        header.copy_from_slice(&src[..28]);
        header[..2].copy_from_slice(&mask.to_le_bytes());
        Self::decode(&header)?.with_local(&src[28..])
    }
    fn with_local(mut self, data: &[u8]) -> Option<Self> {
        if data.iter().any(|&v| v > 100) {
            return None;
        }
        self.local.as_flattened_mut().copy_from_slice(data);
        Some(self)
    }
    fn decode(data: &[u8]) -> Option<Self> {
        let patch = Self {
            enabled: u16::from_le_bytes([data[0], data[1]]),
            local: LOCAL,
            params: data[2..14].try_into().ok()?,
            order: data[14..26].try_into().ok()?,
            profile: data[26],
            output: data[27],
        };
        let mut seen = 0u16;
        for &v in &patch.order {
            if v >= COUNT as u8 || seen & (1 << v) != 0 {
                return None;
            }
            seen |= 1 << v;
        }
        (patch.enabled & !MASK == 0
            && patch.params.iter().all(|v| *v <= 100)
            && patch.profile < 100
            && patch.output <= 100)
            .then_some(patch)
    }
}

pub const PRESETS: [Patch; 3] = [
    Patch::new(0x3f3, [27, 30, 46, 36, 20, 38, 63, 38, 31, 20, 50, 100]),
    Patch::new(0x279, [27, 25, 58, 20, 46, 52, 38, 28, 29, 12, 50, 100]),
    Patch::new(0x37b, [30, 18, 65, 35, 52, 61, 55, 32, 38, 16, 50, 100]),
];

/// Counts channel messages only. Clock, Active Sensing and diagnostic SysEx
/// must not hide a foot controller's most recent command.
#[derive(Default, Clone, Copy)]
pub struct InputStats {
    pub received: u32,
    pub applied: u32,
    pub last: u32,
}
pub struct Player {
    patches: [Patch; 3],
    banks: [Bank; BANKS],
    // BLE patch imports preserve the last settings saved on the pedal,
    // including the startup bank/preset and MASTER before the ADC clamp.
    boot: [u8; 12],
    pub bank: u8,
    pub target_bank: u8,
    pub recall_mask: u128,
    pub replaced: u128,
    pub preset: u8,
    pub selected: u8,
    pub native_slot: bool,
    pub bypass: bool,
    pub volume: u8,
    // The shared SavePrompt owns the name editor. These flags arbitrate
    // concurrent MIDI requests and publish the result to diagnostics.
    pub save_open: bool,
    pub write_error: bool,
    pub stomp: bool,
    pub trim: u8,
    pub usb: u8,
    pub bluetooth: bool,
    pub link: bool,
    pub bt_level: u8,
    pub drum: bool,
    pub style: u8,
    pub bpm: u8,
    pub drum_level: u8,
    pub slot: u8,
    pub ticks: [i32; 4],
    pub commit: bool,
    pub profile_name: [u8; 12],
    pub profile_error: u8,
    pub cursor: Option<u8>,
    pub loaded: u8,
    pub master_moved: bool,
    pub ble_count: u32,
    pub ble_trace: [u32; 6],
    pub inputs: [InputStats; 3],
    // One USB pass can contain a full burst of short messages. Hold replies
    // until the board drops the audio guard and finishes any Suite response.
    feedback: [[u8; 3]; 64],
    feedback_len: u8,
    pub(super) stomp_leds: Option<[u8; 3]>,
    pub source: u8,
    bank_select: [Option<(u8, u8)>; 3],
    pub channel: u8,
    trs: MidiByteParser,
    radio: MidiByteParser,
    midi: UsbMidiInput,
    sysex: [u8; 250],
    pub query: u8,
}

impl Player {
    pub const fn new() -> Self {
        Self {
            patches: PRESETS,
            banks: [PRESETS; BANKS],
            boot: [0, 35, 50, 50, 35, 0, 100, 14, 0, 0, 0, 0],
            bank: 0,
            target_bank: 0,
            recall_mask: 0,
            replaced: 0,
            preset: 0,
            selected: 4,
            native_slot: true,
            bypass: false,
            volume: 35,
            save_open: false,
            write_error: false,
            stomp: false,
            trim: 50,
            usb: 50,
            bluetooth: false,
            link: false,
            bt_level: 35,
            drum: false,
            style: 0,
            bpm: 100,
            drum_level: 14,
            slot: 0,
            ticks: [0; 4],
            commit: false,
            profile_name: [b' '; 12],
            profile_error: 0,
            cursor: None,
            loaded: 255,
            master_moved: false,
            ble_count: 0,
            ble_trace: [0; 6],
            inputs: [InputStats {
                received: 0,
                applied: 0,
                last: 0,
            }; 3],
            feedback: [[0; 3]; 64],
            feedback_len: 0,
            stomp_leds: None,
            source: 3,
            bank_select: [None; 3],
            channel: 0,
            trs: MidiByteParser::new(),
            radio: MidiByteParser::new(),
            midi: UsbMidiInput::new(),
            sysex: [0; 250],
            query: 0,
        }
    }

    // Snapshot only the confirmed destination. Edits to other working
    // presets must never leak into a save of a different patch.
    pub fn can_save(&self) -> bool {
        let patch = self.patch();
        !self.native_slot
            || (self.cursor.is_none()
                && (patch.enabled & (1 << SNAP) == 0
                    || (self.loaded == patch.profile && self.profile_error == 0)))
    }
    fn globals(&self) -> [u8; 12] {
        [
            self.slot,
            self.volume,
            self.trim,
            self.usb,
            self.bt_level,
            self.style,
            self.bpm,
            self.drum_level,
            self.bypass as u8,
            self.stomp as u8,
            self.target_bank,
            0,
        ]
    }

    pub fn bank_data(&self, index: u8) -> &Bank {
        if index == 127 {
            &self.patches
        } else {
            &self.banks[index as usize]
        }
    }

    /// Populate both the committed and current bank before the first recall.
    pub(super) fn seed(&mut self, idx: usize, patch: Patch) {
        self.banks[idx / 3][idx % 3] = patch;
        if idx / 3 == self.bank as usize {
            self.patches[idx % 3] = patch;
        }
    }

    pub fn record(&self) -> [u8; RECORD] {
        let mut dest = self.banks[self.target_bank as usize];
        dest[self.slot as usize] = self.patch();
        let mut out = self.bank_record(self.target_bank, &dest);
        out[4..16].copy_from_slice(&self.globals());
        out
    }

    // A background save must never publish a SAVE draft, change the boot
    // slot or capture a temporary MIDI MASTER/bypass override.
    pub(super) fn background_record(&self, patch: Option<(usize, Patch)>) -> [u8; RECORD] {
        let mut record = if let Some((idx, patch)) = patch {
            let mut dest = self.banks[idx / 3];
            dest[idx % 3] = patch;
            self.bank_record((idx / 3) as u8, &dest)
        } else {
            self.bank_record(0, &self.banks[0])
        };
        record[6..12].copy_from_slice(&self.globals()[2..8]);
        record
    }
    pub(super) fn published(&mut self, record: &[u8; RECORD], patch: Option<(usize, Patch)>) {
        self.boot.copy_from_slice(&record[4..16]);
        if let Some((idx, value)) = patch {
            self.banks[idx / 3][idx % 3] = value;
        }
    }
    pub fn bank_record(&self, index: u8, dest: &Bank) -> [u8; RECORD] {
        let mut out = [0u8; RECORD];
        out[..4].copy_from_slice(b"ODP3");
        out[4..16].copy_from_slice(&self.boot);
        for (b, stored) in self.banks[..ROOT_BANKS].iter().enumerate() {
            let bank = if b == index as usize { dest } else { stored };
            for (i, p) in bank.iter().enumerate() {
                if b == 0 {
                    p.encode(&mut out[16 + i * 28..]);
                    let at = OLD_RECORD + i * 2 * COUNT;
                    out[at..at + 2 * COUNT].copy_from_slice(p.local.as_flattened());
                } else {
                    let at = V2 + ((b - 1) * 3 + i) * PATCH_BYTES;
                    p.write_midi(&mut out[at..at + PATCH_BYTES]);
                }
            }
        }
        out
    }

    /// Migrate device levels and drum controls only. Always start the new
    /// factory bank on P001 with the original routing and bypass off.
    pub fn inherit_controls(&mut self, previous: &[u8]) {
        if previous.len() != RECORD {
            return;
        }
        let mut init = self.record();
        init[5..12].copy_from_slice(&previous[5..12]);
        self.restore(&init);
    }

    pub fn restore(&mut self, data: &[u8]) -> bool {
        let legacy = data.len() == OLD_RECORD && &data[..4] == b"ODP1";
        let v3 = data.len() == RECORD && &data[..4] == b"ODP3";
        if !(legacy || v3 || (data.len() == V2 && &data[..4] == b"ODP2"))
            || data[4] > 2
            || data[5..9].iter().any(|v| *v > 100)
            || data[9] >= 16
            || !(40..=250).contains(&data[10])
            || data[11] > 100
            || data[12..14].iter().any(|v| *v > 1)
            || data[14] as usize >= BANKS
            || (!v3 && data[14] != 0)
            || data[15] != 0
            || data[100..OLD_RECORD] != [0; 8]
        {
            return false;
        }
        let mut next = [PRESETS; ROOT_BANKS];
        for (i, p) in next[0].iter_mut().enumerate() {
            let Some(pp) = Patch::decode(&data[16 + 28 * i..]) else {
                return false;
            };
            if legacy {
                *p = pp;
            } else {
                let at = OLD_RECORD + i * 2 * COUNT;
                let Some(pp) = pp.with_local(&data[at..at + 2 * COUNT]) else {
                    return false;
                };
                *p = pp;
            }
        }
        if v3 {
            for (p, src) in next[1..]
                .iter_mut()
                .flatten()
                .zip(data[V2..].chunks_exact(PATCH_BYTES))
            {
                let Some(pp) = Patch::from_midi(src) else {
                    return false;
                };
                *p = pp;
            }
        }
        self.banks[..ROOT_BANKS].copy_from_slice(&next);
        self.banks[ROOT_BANKS..].fill(PRESETS);
        self.boot.copy_from_slice(&data[4..16]);
        self.bank = data[14];
        self.target_bank = self.bank;
        self.patches = self.banks[self.bank as usize];
        self.slot = data[4];
        self.pick(data[4], false);
        self.volume = data[5];
        self.trim = data[6];
        self.usb = data[7];
        self.bt_level = data[8];
        self.style = data[9];
        self.bpm = data[10];
        self.drum_level = data[11];
        self.bypass = data[12] != 0;
        self.stomp = data[13] != 0;
        true
    }

    pub fn recall(&mut self, bank: u8, slot: u8) {
        self.recall_mask |= if self.bank != bank {
            7 << (bank * 3)
        } else {
            1 << (bank * 3 + slot)
        };
        if self.bank != bank {
            self.patches = self.banks[bank as usize];
        }
        self.bank = bank;
        self.target_bank = bank;
        self.slot = slot;
        self.patches[slot as usize] = self.banks[bank as usize][slot as usize];
        self.pick(slot, false);
    }

    // Publish only after verified NOR success. Keep unrelated working edits.
    pub fn replace(&mut self, bank: u8, slot: u8, value: Bank) {
        let mask = if slot == 3 {
            7 << (3 * bank)
        } else {
            1 << (3 * bank + slot)
        };
        for i in 0..3 {
            if value[i] != self.banks[bank as usize][i] {
                self.replaced |= 1 << (3 * bank as usize + i);
            }
        }
        self.recall_mask |= mask;
        self.banks[bank as usize] = value;
        if bank == self.bank {
            if slot == 3 {
                self.patches = value;
            } else {
                self.patches[slot as usize] = value[slot as usize];
            }
            if slot == 3 || slot == self.preset {
                self.cursor = None;
                self.profile_error = 0;
            }
        }
    }

    pub fn saved(&mut self, ok: bool) {
        self.commit = false;
        self.write_error = !ok;
        if ok {
            self.boot = self.globals();
            self.banks[self.target_bank as usize][self.slot as usize] = self.patch();
            let bypass = self.bypass;
            self.recall(self.target_bank, self.slot);
            self.bypass = bypass;
        }
    }
    pub fn reset_ble(&mut self) {
        self.radio.reset();
        self.bank_select[MidiTransport::Ble as usize] = None;
    }
    pub fn ble(&mut self, b: u8) {
        if let Some(message) = self.ble_message(b) {
            self.route(MidiTransport::Ble, message);
        }
    }
    pub(super) fn ble_message(&mut self, b: u8) -> Option<MidiMessage> {
        if b == 0xf0 {
            self.reset_ble();
            return None;
        }
        if let Some(message) = self.radio.feed_byte(b) {
            self.ble_count = self.ble_count.wrapping_add(1);
            // CC102 has no effect assignment. Record actual decoded values
            // so a lost event followed by a duplicate cannot pass a test.
            if let MidiMessage::ControlChange { cc: 102, val, .. } = message {
                let t = &mut self.ble_trace;
                t[0] = t[0].wrapping_add(1);
                if val == 0 {
                    t[1..].fill(0);
                }
                if t[1] != u32::from(val) {
                    t[2] = t[2].wrapping_add(1);
                }
                t[1] = t[1].wrapping_add(1);
                t[3] = val.into();
                if val < 64 {
                    t[4 + usize::from(val / 32)] |= 1 << (val % 32);
                }
            }
            return Some(message);
        }
        None
    }
    pub fn reject_profile(&mut self, previous: Patch, index: u8) {
        self.cursor = Some(self.patch().profile);
        let slot = &mut self.patches[self.preset as usize];
        if slot.profile != previous.profile && self.preset == index {
            slot.profile = previous.profile;
            slot.enabled = (slot.enabled & !(1 << SNAP)) | (previous.enabled & (1 << SNAP));
        } else {
            slot.enabled &= !(1 << SNAP);
        }
    }
    pub fn patch_mut(&mut self) -> &mut Patch {
        &mut self.patches[self.preset as usize]
    }
    pub fn patch(&self) -> Patch {
        self.patches[self.preset as usize]
    }
    pub fn status(&self) -> u32 {
        self.patch().enabled as u32 | (self.preset as u32) << 16 | (self.bypass as u32) << 24
    }
    pub fn pick(&mut self, preset: u8, toggle: bool) {
        self.bypass = toggle && self.preset == preset && !self.bypass;
        self.preset = preset;
        self.cursor = None;
        self.profile_error = 0;
        self.selected = 4;
        if self.save_open {
            self.save_open = false;
            self.target_bank = self.bank;
            self.slot = preset;
        }
        self.write_error = false;
    }

    /// Keep the OGP2 wire values independent of the LCD renderer's UiPage.
    pub fn panel_page(&self) -> u8 {
        if self.write_error {
            7
        } else if self.save_open {
            4
        } else {
            0
        }
    }

    pub fn values(&self) -> [u8; 3] {
        if self.save_open || self.write_error {
            return [self.slot + 1, self.target_bank + 1, self.volume];
        }
        let p = self.patch();
        let i = self.selected as usize;
        if self.native_slot && self.selected == SNAP {
            [p.params[i], self.cursor.unwrap_or(p.profile) + 1, p.output]
        } else {
            [p.params[i], p.local[0][i], p.local[1][i]]
        }
    }

    pub fn panel_report(&self) -> [u32; 12] {
        let [a, b, c] = self.values();
        let flags = self.stomp as u8
            | (self.drum as u8) << 1
            | (self.bluetooth as u8) << 2
            | (self.link as u8) << 3;
        let params = self.patch().params;
        [
            u32::from_le_bytes(*b"OGP2"),
            self.status(),
            u32::from_le_bytes([self.panel_page(), self.selected, flags, self.slot]),
            u32::from_le_bytes([a, b, c, self.volume]),
            self.ticks[0] as u32,
            self.ticks[1] as u32,
            self.ticks[2] as u32,
            self.ticks[3] as u32,
            u32::from_le_bytes([params[0], params[1], params[2], params[3]]),
            u32::from_le_bytes([params[4], params[5], params[6], params[7]]),
            u32::from_le_bytes([params[8], params[9], self.trim, self.usb]),
            u32::from_le_bytes([self.style, self.bpm, self.drum_level, self.bt_level]),
        ]
    }
    pub fn leds(&self) -> Output {
        let mut out = Output {
            tx: [0; 4],
            gpio2_15: false,
        };
        for i in 0..10 {
            out = out.with_led(
                i,
                u8::from(!self.bypass && self.patch().enabled & (1 << i) != 0),
            );
        }
        for i in 10..13 {
            out = out.with_led(i, 0);
        }
        for i in 0..3 {
            let color = if let Some(colors) = self.stomp_leds.filter(|_| self.stomp) {
                if self.bypass { 0 } else { colors[i as usize] }
            } else if self.stomp {
                if !self.bypass && self.patch().enabled & (1 << [3, 7, 8][i as usize]) != 0 {
                    [1, 2, 3][i as usize]
                } else {
                    0
                }
            } else if i != self.preset {
                0
            } else if self.bypass {
                7
            } else {
                [2, 3, 1][i as usize]
            };
            out = out.with_led(13 + i, color);
        }
        out
    }
    // USB and BLE have independent parsers. Only USB accepts SAVE and audio probes.
    pub fn midi(&mut self, b: u8) -> bool {
        self.usb_byte(b, |_| {}, |p, msg| p.route(MidiTransport::Usb, msg))
    }
    pub(super) fn usb_byte(
        &mut self,
        b: u8,
        suite: impl FnOnce(&[u8]),
        on_message: impl FnOnce(&mut Self, MidiMessage),
    ) -> bool {
        match self.midi.feed(b, &mut self.sysex) {
            Some(MidiEvent::SysEx(frame @ [0xf0, 0x7f, ..])) => suite(frame),
            Some(MidiEvent::Message(message)) => on_message(self, message),
            Some(MidiEvent::SysEx([0xf0, 0x7d, b'G', b'P', id, 0xf7]))
                if *id < 48 && *id != 13 && id & 1 != 0 =>
            {
                self.query = *id;
                return true;
            }
            Some(MidiEvent::SysEx(
                [
                    0xf0,
                    0x7d,
                    b'G',
                    b'P',
                    13,
                    b'S',
                    b'A',
                    b'V',
                    b'E',
                    slot,
                    0xf7,
                ],
            )) if *slot == self.preset && !self.save_open => {
                self.query = 13;
                self.slot = self.preset;
                self.target_bank = self.bank;
                self.commit = true;
                return true;
            }
            _ => {}
        }
        false
    }
    pub fn reset_trs(&mut self) {
        self.trs.reset();
        self.bank_select[MidiTransport::Trs as usize] = None;
    }

    pub fn trs(&mut self, byte: u8) {
        if let Some(message) = self.trs.feed_byte(byte) {
            self.route(MidiTransport::Trs, message);
        }
    }

    pub(super) fn trs_message(&mut self, b: u8) -> Option<MidiMessage> {
        self.trs.feed_byte(b)
    }

    pub(super) fn queue_feedback(&mut self, bytes: [u8; 3], len: u8) {
        if matches!(len, 2 | 3)
            && let Some(out) = self.feedback.get_mut(self.feedback_len as usize)
        {
            *out = bytes;
            self.feedback_len += 1;
        }
    }

    pub fn drain_feedback(&mut self, mut send: impl FnMut(&[u8])) {
        for bytes in &self.feedback[..self.feedback_len as usize] {
            let len = if matches!(bytes[0] >> 4, 12 | 13) {
                2
            } else {
                3
            };
            send(&bytes[..len]);
        }
        self.feedback_len = 0;
    }

    pub(super) fn record_channel(&mut self, transport: MidiTransport, msg: MidiMessage) {
        if msg.channel().is_none() {
            return;
        }
        let stats = &mut self.inputs[transport as usize];
        stats.received = stats.received.wrapping_add(1);
        let (status, a, b) = msg.raw_triplet();
        stats.last = u32::from_le_bytes([status, a, b, 0]);
    }
    pub(super) fn mark_applied(&mut self, transport: MidiTransport) {
        let stats = &mut self.inputs[transport as usize];
        stats.applied = stats.applied.wrapping_add(1);
        stats.last |= 1 << 24;
    }

    pub(super) fn route(&mut self, transport: MidiTransport, msg: MidiMessage) {
        self.record_channel(transport, msg);
        let Some(ch) = msg.channel() else { return };
        if !transport_allowed(self.source, transport) || !channel_matches(self.channel, ch) {
            return;
        }
        match msg {
            MidiMessage::ProgramChange { pgm, .. } if (pgm as usize) < BANKS * 3 => {
                // D5 controllers send PC 0/1/2 relative to the current
                // bank. CC0 on that input and channel explicitly picks the
                // bank of the next PC. Extended PC 3..98 selects 2A..33C.
                let selected = self.bank_select[transport as usize].take();
                let bank = if pgm >= 3 {
                    pgm / 3
                } else {
                    selected
                        .filter(|&(c, _)| c == ch)
                        .map_or(self.bank, |(_, b)| b)
                };
                if bank == self.bank {
                    self.pick(pgm % 3, false);
                } else {
                    self.save_open = false;
                    self.recall(bank, pgm % 3);
                }
            }
            MidiMessage::ControlChange { cc: 0, val, .. } => {
                self.bank_select[transport as usize] = (val < BANKS as u8).then_some((ch, val));
                if val >= BANKS as u8 {
                    return;
                }
            }
            MidiMessage::ControlChange { cc, val, .. } => {
                let Some((control, value)) = Control::decode(cc, val) else {
                    return;
                };
                let p = &mut self.patches[self.preset as usize];
                match control {
                    Control::Master => self.volume = value,
                    Control::Bypass => self.bypass = value != 0,
                    Control::Parameter { block, knob } => {
                        self.selected = block;
                        if knob == 0 {
                            p.params[block as usize] = value;
                        } else {
                            p.local[knob as usize - 1][block as usize] = value;
                        }
                    }
                    Control::Profile => {
                        self.cursor = None;
                        self.profile_error = 0;
                        p.profile = value;
                        self.selected = SNAP;
                    }
                    Control::Output => p.output = value,
                    Control::Power(block) => {
                        p.enabled = (p.enabled & !(1 << block)) | (u16::from(value) << block);
                    }
                    Control::Position(block) => p.move_to(block, value as usize),
                }
            }
            _ => return,
        }
        self.mark_applied(transport);
    }
}

pub fn status_frame(words: [u32; 12]) -> [u8; 66] {
    let mut buf = [0; 66];
    buf[..5].copy_from_slice(&[0xf0, 0x7d, 0x47, 0x50, 2]);
    for (word, chunk) in words.into_iter().zip(buf[5..65].chunks_exact_mut(5)) {
        chunk.copy_from_slice(&packed(word));
    }
    buf[65] = 0xf7;
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_paths_filter_independent_streams_and_never_save_from_jack() {
        let mut p = Player::new();
        p.channel = 2;
        p.source = 0;
        for byte in [0xc0, 1, 0xc1, 8] {
            p.midi(byte);
            p.ble(byte);
            p.trs(byte);
        }
        assert_eq!((p.bank, p.preset), (2, 2));
        assert_eq!(p.inputs.map(|s| s.applied), [0, 0, 1]);
        p.trs(0xb1);
        p.trs(64);
        p.trs(0xf8);
        p.trs(127);
        assert!(p.bypass);
        p.reset_trs();
        for b in [64, 0, 0xf0, 0x7d, 71, 80, 13, 83, 65, 86, 69, 2, 0xf7] {
            p.trs(b);
        }
        assert!(p.bypass && !p.commit);
        p.source = 3;
        for b in [0xb1, 0, 0] {
            p.midi(b);
        }
        p.midi(0xc1);
        p.ble(0xc1);
        p.midi(0);
        assert_eq!((p.bank, p.preset), (0, 0));
        p.ble(4);
        assert_eq!((p.bank, p.preset), (1, 1));
        assert_eq!(p.inputs.map(|s| s.applied), [2, 1, 2]);
    }
    #[test]
    fn every_address_on_each_transport_and_invalid_pc_bounds() {
        fn usb(p: &mut Player, b: u8) {
            p.midi(b);
        }
        for send in [usb as fn(&mut Player, u8), Player::ble, Player::trs] {
            let mut p = Player::new();
            for pgm in 0..99 {
                send(&mut p, 0xc0);
                send(&mut p, pgm);
                assert_eq!((p.bank, p.preset), (pgm / 3, pgm % 3));
            }
            assert_eq!(p.recall_mask >> 96, 7);
            for pgm in 99..=127 {
                send(&mut p, 0xc0);
                send(&mut p, pgm);
                assert_eq!((p.bank, p.preset), (32, 2));
            }
            for bank in (0..33).rev() {
                for b in [0xb0, 0, bank, 0xc0, 1] {
                    send(&mut p, b);
                }
                assert_eq!((p.bank, p.preset), (bank, 1));
            }
        }
    }

    #[test]
    fn radio_probe_checks_order_without_editing_or_counting_usb() {
        let mut p = Player::new();
        let before = p.record();
        for x in [0, 1, 3, 3, 4] {
            for b in [0xb0, 102, x] {
                p.ble(b);
            }
        }
        assert_eq!(p.ble_trace, [5, 5, 1, 4, 0b11011, 0]);
        for x in 0..64 {
            for b in [0xb0, 102, x] {
                p.ble(b);
                p.midi(b);
            }
        }
        assert_eq!(p.ble_count, 69);
        assert_eq!(p.ble_trace, [69, 64, 0, 63, u32::MAX, u32::MAX]);
        assert_eq!(p.record(), before);
        for x in [0, 2, 1] {
            for b in [0xb0, 102, x] {
                p.ble(b);
            }
        }
        assert_eq!(p.ble_trace, [72, 3, 2, 1, 7, 0]);
    }

    #[test]
    fn switching_preserves_working_edits_and_bypass_leds() {
        let mut p = Player::new();
        p.pick(0, true);
        assert!(p.bypass);
        p.pick(1, true);
        assert_eq!(p.status(), 0x10279);
        p.patch_mut().params[3] = 28;
        p.pick(2, true);
        p.patch_mut().local[1][9] = 100;
        p.pick(1, true);
        assert_eq!(p.patch().params[3], 28);
        assert_ne!(p.leds(), Player::new().leds());
        assert_eq!(p.banks[0], PRESETS);
    }

    #[test]
    fn report_retains_knobs_and_panel_flags() {
        let mut p = Player::new();
        p.ticks = [0, 2, 3, -4];
        p.drum = true;
        p.bluetooth = true;
        p.link = true;
        p.stomp = true;
        let words = p.panel_report();
        assert_eq!(words[0].to_le_bytes(), *b"OGP2");
        assert_eq!(words[2].to_le_bytes(), [0, 4, 15, 0]);
        assert_eq!(words[3].to_le_bytes(), [20, 50, 50, 35]);
        assert_eq!(&words[4..8], &[0, 2, 3, (-4i32) as u32]);
        assert_eq!(words[11].to_le_bytes(), [0, 100, 14, 35]);
    }

    #[test]
    fn panel_save_failure_keeps_destination_for_retry() {
        let mut p = Player::new();
        p.patch_mut().params[4] = 40;
        let edited = p.patch();
        p.save_open = true;
        p.slot = 1;
        assert_eq!(p.panel_report()[2].to_le_bytes(), [4, 4, 0, 1]);
        assert_eq!(p.values(), [2, 1, 35]);
        p.commit = true;
        p.saved(false);
        assert!(p.save_open && p.write_error && !p.commit);
        assert_eq!(p.panel_page(), 7);
        assert_eq!(p.banks[0], PRESETS);
        assert_eq!(p.patch(), edited);
        p.commit = true;
        p.saved(true);
        assert!(!p.save_open && !p.write_error && !p.commit);
        assert_eq!(p.panel_page(), 0);
        assert_eq!((p.preset, p.patch()), (1, edited));
        p.patch_mut().enabled ^= 16;
        assert_ne!(p.patch(), edited);
        p.recall(0, 1);
        assert_eq!(p.patch(), edited);
        assert_eq!(p.banks[0][0], PRESETS[0]);
    }

    #[test]
    fn program_change_cancels_pending_destination_and_usb_save_cannot_interrupt_editing() {
        let frame = [0xf0, 0x7d, b'G', b'P', 13, b'S', b'A', b'V', b'E', 0, 0xf7];
        for ble in [false, true] {
            for pgm in [0, 1] {
                let mut p = Player::new();
                p.slot = 2;
                p.target_bank = 1;
                p.save_open = true;
                for b in frame {
                    assert!(!p.midi(b));
                }
                assert!(p.save_open && !p.commit);
                assert_eq!((p.slot, p.target_bank), (2, 1));
                for b in [0xc0, pgm] {
                    if ble {
                        p.ble(b);
                    } else {
                        assert!(!p.midi(b));
                    }
                }
                assert_eq!((p.bank, p.preset, p.target_bank, p.slot), (0, pgm, 0, pgm));
                assert!(!p.save_open && !p.commit);
                assert_eq!(p.banks, [PRESETS; BANKS]);
            }
        }
    }

    #[test]
    fn panel_save_to_third_bank_and_recall_first() {
        let mut p = Player::new();
        p.patch_mut().params[4] = 32;
        p.patch_mut().local[0][4] = 44;
        p.patch_mut().local[1][4] = 64;
        let edited = p.patch();
        assert_ne!(edited, PRESETS[0]);
        p.save_open = true;
        p.slot = 1;
        p.target_bank = 2;
        p.commit = true;
        p.bypass = true;
        assert!(p.can_save());
        let data = p.record();
        p.saved(true);
        assert_eq!((p.bank, p.preset, p.patch()), (2, 1, edited));
        let mut boot = Player::new();
        assert!(boot.restore(&data));
        assert_eq!((boot.bank, boot.preset, boot.patch()), (2, 1, edited));
        assert!(boot.bypass && p.bypass);
        assert_eq!(boot.banks, p.banks);
        assert_eq!(boot.banks[0], PRESETS);
        assert_eq!(boot.banks[1], PRESETS);
        boot.recall(0, 0);
        assert_eq!((boot.bank, boot.preset, boot.patch()), (0, 0, PRESETS[0]));
        assert!(!boot.commit);
        assert_eq!(boot.banks, p.banks);
    }

    #[test]
    fn all_three_reported_parameters_per_block_survive_reboot() {
        for id in 0..COUNT {
            let mut p = Player::new();
            p.selected = id as u8;
            let initial = p.patch();
            let before = p.values();
            let block = id as u8;
            let [second, third] = if block == SNAP {
                [32, 33]
            } else {
                [70 + block, 82 + block]
            };
            for b in [0xb0, 20 + block, 101, second, 3, third, 8] {
                p.midi(b);
            }
            let after = p.values();
            assert!(before.iter().zip(after).all(|(a, b)| *a != b));
            for i in 0..COUNT {
                if i == id {
                    continue;
                }
                assert_eq!(p.patch().params[i], initial.params[i]);
                for j in 0..2 {
                    assert_eq!(p.patch().local[j][i], initial.local[j][i]);
                }
            }
            assert_eq!(p.volume, 35);
            let mut q = Player::new();
            let mut data = p.record();
            assert!(q.restore(&data));
            q.selected = block;
            assert_eq!(q.values(), after);
            data[RECORD - 1] = 101;
            assert!(!q.restore(&data));
        }
    }
    #[test]
    fn read_0402_presets_without_rewriting_nor() {
        let mut p = Player::new();
        for b in [0xb0, 32, 3, 30, 69, 33, 74, 31, 117, 63, 8, 50, 127] {
            p.midi(b);
        }
        let data = p.record();
        let mut old = [0; OLD_RECORD];
        old.copy_from_slice(&data[..OLD_RECORD]);
        old[..4].copy_from_slice(b"ODP1");
        let mut q = Player::new();
        assert!(q.restore(&old));
        assert_eq!(p.patch(), q.patch());
        assert!(!q.commit);
        assert_eq!(q.record(), data);
        for b in [0xb0, 78, 50, 90, 33] {
            q.midi(b);
        }
        assert_eq!(q.values(), [31, 39, 25]);
        assert_eq!(q.volume, 35);
    }
    #[test]
    fn d1_power_cycle_atomic_restore() {
        let mut p = Player::new();
        for b in [
            0xb0, 24, 127, 0xc0, 2, 0xb0, 32, 49, 30, 110, 33, 83, 50, 127, 51, 127, 62, 0,
        ] {
            p.midi(b);
        }
        p.loaded = 49;
        assert!(p.can_save());
        for b in [0xf0, 0x7d, b'G', b'P', 13, b'S', b'A', b'V', b'E', 2, 0xf7] {
            p.midi(b);
        }
        assert!(p.commit);
        let bytes = p.record();
        let edited = p.patch();
        assert_eq!((edited.order[0], edited.profile), (SNAP, 49));
        p.saved(false);
        assert_eq!(p.banks[0], PRESETS);
        assert!(p.write_error && !p.save_open && !p.commit);
        assert_eq!(p.panel_page(), 7);
        let mut q = Player::new();
        assert!(q.restore(&bytes));
        assert_eq!(q.preset, 2);
        assert_eq!(q.patch(), edited);
        assert_eq!(q.banks[0][0], PRESETS[0]);
        assert_eq!(q.record(), bytes);
        for i in [0, 4, 6, 12, 15, 17, 18, 30, 42, 43, 90, 107] {
            let mut bad = bytes;
            bad[i] = 255;
            assert!(!q.restore(&bad));
            assert_eq!(q.record(), bytes);
        }
        let mut dup = bytes;
        dup[30] = dup[31];
        assert!(!q.restore(&dup));
    }
    #[test]
    fn rejected_profile_blocks_save_until_a_valid_profile_is_loaded() {
        let mut p = Player::new();
        let before = p.patch();
        p.loaded = before.profile;
        for b in [0xb0, 32, 1, 50, 127] {
            p.midi(b);
        }
        p.reject_profile(before, 0);
        p.profile_error = 2;
        assert_eq!(p.patch(), before);
        assert_eq!(p.values()[1], 2);
        assert!(!p.can_save());
        // Reassigning SNAP to a Suite effect removes the profile dependency.
        p.native_slot = false;
        assert!(p.can_save());
        p.native_slot = true;
        for b in [0xb0, 32, 2, 50, 127, 62, 7] {
            p.midi(b);
        }
        assert_eq!(p.patch().profile, 2);
        assert_eq!(p.patch().position(SNAP), 7);
        assert_ne!(p.patch().enabled & (1 << SNAP), 0);
        assert!(!p.can_save());
        p.loaded = 2;
        assert!(p.can_save());
    }
    #[test]
    fn only_exact_usb_confirmation_commits() {
        let mut p = Player::new();
        for b in [0xc0, 2, 0xb0, 31, 64] {
            p.ble(b);
        }
        assert_eq!((p.preset, p.ble_count, p.patch().params[11]), (2, 2, 50));
        let frame = [0xf0, 0x7d, 0x47, 0x50, 13, b'S', b'A', b'V', b'E', 2, 0xf7];
        for b in frame {
            p.ble(b);
        }
        assert!(!p.commit);
        for i in 0..frame.len() {
            let mut bad = frame;
            bad[i] ^= 1;
            for b in bad {
                p.midi(b);
            }
            assert!(!p.commit);
        }
        for b in &frame[..10] {
            assert!(!p.midi(*b));
        }
        assert!(!p.commit);
        assert!(p.midi(0xf7));
        assert!(p.commit);
        assert_eq!(p.slot, 2);
    }
    #[test]
    fn complete_private_requests_only() {
        let mut p = Player::new();
        for cmd in [1, 3, 5, 7, 0, 6, 8] {
            for b in [0xf0, 0x7d, 0x47, 0x50, cmd] {
                assert!(!p.midi(b));
            }
            assert_eq!(p.midi(0xf7), matches!(cmd, 1 | 3 | 5 | 7));
        }
        for b in [0xf0, 0x7d, 0x47, 0x50, 5, 0, 0xf7] {
            assert!(!p.midi(b));
        }
    }
    #[test]
    fn midi_and_status() {
        let mut p = Player::new();
        for b in [0xc0, 2, 0xb0, 64, 127, 24, 127, 44, 0] {
            assert!(!p.midi(b));
        }
        assert_eq!(p.status(), 0x102036b);
        assert_eq!(p.patch().params[4], 100);
        for b in [
            0xf0, 0x7d, 0x47, 0x50, 1, 2, 0xf7, 0xf0, 0x7d, 0x47, 0xf8, 0x50, 1,
        ] {
            assert!(!p.midi(b));
        }
        assert!(p.midi(0xf7));
        assert!(!p.midi(0xf7));
        let packet = status_frame([u32::MAX; 12]);
        assert!(packet[1..65].iter().all(|&x| x < 128));
        assert_eq!(&packet[60..], [127, 127, 127, 127, 15, 247]);
    }
}
