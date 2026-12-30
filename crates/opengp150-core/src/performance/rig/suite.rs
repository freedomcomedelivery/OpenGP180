// SPDX-License-Identifier: GPL-3.0-only
//! USB Suite adapter. Reuse the upstream codec and live node but never hand a
//! GP-150 flash, firmware update or factory-reset command to the GP-180.
use super::*;
use crate::fw_node::{FwSysExReceiver, emit_ack};
use crate::{CustomFwInfo, CustomTelemetry, PRESET_SCENES_WIRE_LEN, SCENE_COUNT};

#[derive(Default)]
pub struct Editor(FwSysExReceiver);

impl Editor {
    pub const fn new() -> Self {
        Self(FwSysExReceiver::new())
    }

    /// Feed one USB byte. The return value still belongs to the D5 diagnostics.
    pub fn byte<H: Platform>(
        &mut self,
        b: u8,
        rig: &mut Rig<H>,
        p: &mut Player,
        mounted: bool,
        mut emit: impl FnMut(&[u8]),
    ) -> bool {
        let mut packet = None;
        let diagnostic = p.usb_byte(
            b,
            |frame| {
                packet = self.0.decode_frame(frame, &mut emit, true).ok().flatten();
            },
            |p, msg| {
                rig.midi_message(p, og::midi::MidiTransport::Usb, msg, rig.ui.midi_ms());
            },
        );
        if let Some((sub, cmd, body, tag)) = packet {
            let result = rig.suite(p, mounted, sub, cmd, body, |data| {
                FwSysExReceiver::reply(3, cmd, data, tag, &mut emit);
            });
            if !matches!(result, Packet) {
                emit_ack(tag, matches!(result, Ack), &mut emit);
            }
        }
        diagnostic
    }
}

fn slot(body: &[u8]) -> Option<usize> {
    let id = u16::from_le_bytes(body.get(4..6)?.try_into().ok()?) as usize;
    (1..=SLOTS).contains(&id).then(|| id - 1)
}

fn order_valid(order: &[u8]) -> bool {
    let mut seen = 0u16;
    for &i in order {
        if i as usize >= COUNT || (seen >> i) & 1 != 0 {
            return false;
        }
        seen |= 1 << i;
    }
    order.len() == COUNT
}

fn valid_id(id: u32) -> bool {
    let cat = og::effect_category_from_id(id, 0);
    if og::user_fx::is_user_fx_id(id) {
        return (id & 255) < og::USER_FX_SLOTS as u32
            && og::user_fx::user_fx_effect_id(cat as u8, (id & 255) as usize) == id;
    }
    og::is_effect_empty(id) || og::effect_id_for_model(cat, og::effect_model_from_id(id, 0)) == id
}

fn valid_graph(raw: &[u8]) -> bool {
    if raw.len() != PRESET_LEN
        || raw[..2] != 0x3011u16.to_le_bytes()
        || raw[8..10] != 0x3010u16.to_le_bytes()
        || raw[og::PRESET_SCHEMA_OFFSET..og::PRESET_SCHEMA_OFFSET + 2]
            != og::PRESET_SCHEMA_V9.to_le_bytes()
        || raw[0x6c..0x78].iter().any(|&r| r > 2)
        || !order_valid(&raw[0x78..0x84])
    {
        return false;
    }
    let mut serial_nam = [false; 2];
    let mut mix_nam = [false; 2];
    let mut nam = 0;
    let mut loops = 0;
    for s in 0..COUNT {
        let base = 0x84 + s * 0x44;
        let id = u32::from_le_bytes(raw[base + 4..base + 8].try_into().unwrap());
        if !valid_id(id) || raw[base] > 1 || (og::is_effect_empty(id) && raw[base] != 0) {
            return false;
        }
        if !og::is_effect_empty(id) {
            match og::effect_category_from_id(id, s) {
                3 => {
                    if nam >= 2 {
                        return false;
                    }
                    serial_nam[nam] = raw[base] != 0;
                    nam += 1;
                }
                og::CAT_AMP_MIX if raw[base] != 0 => {
                    for (idx, param) in [0, 6].into_iter().enumerate() {
                        let at = og::preset_param_offset(s, param);
                        mix_nam[idx] |=
                            f32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) >= 7.5;
                    }
                }
                og::CAT_USB_FX_LOOP => loops += 1,
                _ => {}
            }
        }
        for k in 0..og::MAX_SLOT_PARAMS {
            let at = og::preset_param_offset(s, k);
            let v = f32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
            if !v.is_finite() || v.abs() > 1_000_000. {
                return false;
            }
        }
    }
    loops <= 1 && !(0..2).any(|i| serial_nam[i] && mix_nam[i])
}

pub(super) enum Outcome {
    Packet,
    Ack,
    Reject,
}
use Outcome::*;

impl<H: Platform> Rig<H> {
    /// Replies are emitted outside the audio guard. A rejected request never
    /// falls through to the GP-150 handlers.
    #[inline(never)]
    pub(super) fn suite(
        &mut self,
        p: &mut Player,
        mounted: bool,
        sub: u8,
        cmd: u32,
        body: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> Outcome {
        self.refresh(p);
        match cmd {
            og::CMD_SESSION_OPEN if sub == 3 && body.is_empty() => {
                send(&[0x70, 0x10, 8, 0, 1, 0, 0, 0])
            }
            og::CMD_CUSTOM_INFO => {
                let mut info = CustomFwInfo::open_default();
                info.banner[..12].copy_from_slice(b"OpenGP180-FW");
                info.banner[12..].copy_from_slice(b"-R51");
                info.capabilities |= CustomFwInfo::USB_FX_LOOP;
                let mut out = [0; CustomFwInfo::WIRE_LEN];
                info.encode(&mut out);
                send(&out);
            }
            og::CMD_CUSTOM_NAM_DIAG => {
                let mut out = [0; og::CustomNamDiag::WIRE_LEN];
                H::brief(|n| n.nam_diag().encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_EXT_DIAG if body.is_empty() => {
                let mut out = [0; og::CustomExtDiag::WIRE_LEN];
                H::brief(|n| n.ext_diag()).encode(&mut out);
                send(&out);
            }
            og::CMD_CUSTOM_TELEMETRY => {
                let mut out = [0; CustomTelemetry::WIRE_LEN];
                H::with(|n| {
                    if let [1, s, ..] = body {
                        n.set_host_gr_slot(((*s as usize) < COUNT).then_some(*s as usize));
                    }
                    n.telemetry().encode(&mut out);
                });
                send(&out);
            }
            og::CMD_CUSTOM_GLOBAL if body == [0] => {
                let mut out = [0; GlobalSettings::WIRE_LEN];
                H::brief(|n| n.global.encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_PRESET_NAMES if body.len() == 2 => {
                let start = body[0] as usize;
                if !(1..=SLOTS).contains(&start) || !(1..=16).contains(&body[1]) {
                    return Reject;
                }
                let len = (body[1] as usize).min(SLOTS + 1 - start);
                let mut out = [0; 4 + 16 * 16];
                out[..4].copy_from_slice(&[
                    start as u8,
                    len as u8,
                    SLOTS as u8,
                    (self.active + 1) as u8,
                ]);
                for (dst, sound) in out[4..]
                    .chunks_exact_mut(16)
                    .zip(&self.saved[start - 1..][..len])
                {
                    dst.copy_from_slice(&sound.preset.raw[0x2c..0x3c]);
                }
                send(&out[..4 + 16 * len]);
            }
            og::CMD_PRESET_READ if sub == 3 && body.len() == 7 && body[6] <= 1 => {
                if body[6] == 0 {
                    let Some(i) = slot(body) else { return Reject };
                    if i != self.active {
                        if p.save_open || p.commit {
                            return Reject;
                        }
                        if self.pending.is_some() {
                            self.flush(p, true);
                            if p.write_error {
                                return Reject;
                            }
                        }
                        p.recall((i / 3) as u8, (i % 3) as u8);
                        self.refresh(p);
                    }
                }
                // The journal stores standalone headers. Only the wire copy
                // gets a bank header. Keep base parameters and scenes separate.
                let mut raw = H::brief(|n| n.active_preset);
                raw[..2].copy_from_slice(&0x3011u16.to_le_bytes());
                raw[4..6].copy_from_slice(&((self.active + 1) as u16).to_le_bytes());
                raw[8..10].copy_from_slice(&0x3010u16.to_le_bytes());
                send(&raw);
            }
            _ if p.save_open || p.commit => return Reject,
            og::CMD_SLOTS_CAB | og::CMD_SLOTS_NAM if matches!(sub, 1 | 3) => {
                return self.library_cmd(p, mounted, cmd, body, send);
            }
            og::CMD_CUSTOM_SLOT_NAMES
            | og::CMD_CUSTOM_USER_FX
            | og::CMD_CUSTOM_LCD_LAYOUT
            | og::CMD_CUSTOM_BULK_XFER
                if sub == 3 =>
            {
                return self.library_cmd(p, mounted, cmd, body, send);
            }
            og::CMD_PRESET_SAVE | og::CMD_PRESET_RENAME
                if sub == 0 && body.len() == 24 && mounted =>
            {
                let Some(i) = slot(body) else {
                    return Reject;
                };
                let rename = cmd == og::CMD_PRESET_RENAME;
                let at = if rename { 6 } else { 8 };
                return if self.suite_save(p, i, &body[at..at + 16], rename) {
                    Ack
                } else {
                    Reject
                };
            }
            og::CMD_CUSTOM_SETLIST if sub == 3 => {
                return self.suite_setlist(p, mounted, body, send);
            }
            og::CMD_CUSTOM_GLOBAL
            | og::CMD_CUSTOM_CTRL_MAP
            | og::CMD_CUSTOM_MIDI_DIAG
            | og::CMD_CUSTOM_MIDI_STOMP
            | og::CMD_CUSTOM_MIDI_CC_MAP
                if sub == 3 =>
            {
                return self.suite_midi(p, cmd, body, send);
            }
            og::CMD_CUSTOM_DRUM if sub == 3 => {
                let mut out = [0u8; og::DrumState::WIRE_LEN];
                if body != [0] {
                    if body.len() != 1 + out.len() || body[0] != 1 {
                        return Reject;
                    }
                    let Some(d) = og::DrumState::decode(&body[1..]) else {
                        return Reject;
                    };
                    p.bpm = d.bpm.clamp(40, 250) as u8;
                    H::brief(|n| n.sync_bpm_to_delays(p.bpm as u16));
                }
                H::brief(|n| n.drum.encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_SCENES => {
                if body != [0]
                    && !self.edit(p, |n| {
                        match body {
                            [1, i] if (*i as usize) < SCENE_COUNT => {
                                n.select_scene(*i);
                            }
                            [2, bytes @ ..] if bytes.len() == PRESET_SCENES_WIRE_LEN => {
                                let Some(sc) = PresetScenes::decode(bytes) else {
                                    return false;
                                };
                                n.active_scenes = sc;
                                n.select_scene(sc.active_scene);
                            }
                            [3, a, b]
                                if (*a as usize) < SCENE_COUNT && (*b as usize) < SCENE_COUNT =>
                            {
                                n.copy_scene(*a, *b)
                            }
                            [4, i] if (*i as usize) < SCENE_COUNT => n.reset_scene(*i),
                            _ => return false,
                        }
                        true
                    })
                {
                    return Reject;
                }
                let mut out = [0; PRESET_SCENES_WIRE_LEN];
                H::with(|n| n.active_scenes.encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_SLOT_ROUTES => {
                if let [1, routes @ ..] = body {
                    if routes.len() != COUNT || routes.iter().any(|&r| r > 2) {
                        return Reject;
                    }
                    self.edit(p, |n| {
                        for (i, &v) in routes.iter().enumerate() {
                            n.set_slot_route(i, v);
                        }
                        true
                    });
                } else if body != [0] {
                    return Reject;
                }
                send(&H::brief(|n| n.dsp.routes));
            }
            og::CMD_GP180_APPLY_PRESET
                if sub == 0 && body.len() >= PRESET_LEN + PRESET_SCENES_WIRE_LEN =>
            {
                let (raw, rest) = body.split_at(PRESET_LEN);
                let (bytes, maps) = rest.split_at(PRESET_SCENES_WIRE_LEN);
                let routing = if maps.is_empty() {
                    None // R3 client, preserve current assignments.
                } else {
                    if maps.len() != PresetControlMap::WIRE_LEN + PresetMidiConfig::WIRE_LEN {
                        return Reject;
                    }
                    let (a, b) = maps.split_at(PresetControlMap::WIRE_LEN);
                    let (Some(ctrl), Some(midi)) =
                        (PresetControlMap::decode(a), PresetMidiConfig::decode(b))
                    else {
                        return Reject;
                    };
                    Some((ctrl, midi))
                };
                if slot(raw) != Some(self.active)
                    || raw[12..14] != H::PRESET_ID.to_le_bytes()
                    || !valid_graph(raw)
                {
                    return Reject;
                }
                let Some(scenes) = PresetScenes::decode(bytes) else {
                    return Reject;
                };
                self.edit(p, |n| {
                    // Preserve the standalone header including its length fields.
                    n.active_preset[14..].copy_from_slice(&raw[14..]);
                    n.active_scenes = scenes;
                    if let Some((ctrl, midi)) = routing {
                        n.ctrl_map = ctrl;
                        n.midi_cfg = midi;
                    }
                    n.sync_dsp_from_active();
                    if scenes.active_scene != 0 {
                        n.select_scene(scenes.active_scene);
                    }
                    true
                });
                return Ack;
            }
            og::CMD_FX_SELECT | og::CMD_FX_POWER | og::CMD_FX_PARAM | og::CMD_CHAIN_ORDER
                if sub == 0 =>
            {
                return if self.edit(p, |n| change(n, cmd, body)) {
                    Ack
                } else {
                    Reject
                };
            }
            _ => return Reject,
        }
        Packet
    }

    pub(super) fn edit(&mut self, p: &mut Player, apply: impl FnOnce(&mut FwNode) -> bool) -> bool {
        let ok = H::with(|n| {
            if !apply(n) {
                return false;
            }
            pull(n, p);
            true
        });
        if ok {
            self.edited = true;
            self.last = p.patch();
            self.use_full_dsp[self.active] = true;
            H::set_original(true);
            self.full = true;
        }
        ok
    }

    #[inline(never)]
    fn suite_save(&mut self, p: &mut Player, i: usize, name: &[u8], rename: bool) -> bool {
        if !rename && !p.can_save() {
            return false;
        }
        if name[0] == 0 || name.iter().any(|&b| b != 0 && b < 32) {
            return false;
        }
        let (mut sound, patch) = if rename {
            (self.saved[i], p.bank_data((i / 3) as u8)[i % 3])
        } else {
            (
                H::brief(|n| Sound::capture(n, self.use_full_dsp[self.active])),
                p.patch(),
            )
        };
        sound.preset.raw[0x2c..0x3c].copy_from_slice(name);
        let update = Some((i, patch));
        let record = p.background_record(update);
        if !self.write(i, &sound, &record, patch, false) {
            p.write_error = true;
            return false;
        }
        p.published(&record, update);
        p.write_error = false;
        self.globals_due = None;
        if rename {
            H::with(|n| {
                n.bank_presets_mut()[i + 1][0x2c..0x3c].copy_from_slice(name);
                if i == self.active {
                    n.active_preset[0x2c..0x3c].copy_from_slice(name);
                }
            });
            if self.pending.is_some_and(|(dest, _, _)| dest == i) {
                self.draft.preset.raw[0x2c..0x3c].copy_from_slice(name);
            }
        } else {
            self.pending = None;
            self.edited = false;
            p.recall((i / 3) as u8, (i % 3) as u8);
            self.refresh(p);
            H::with(|n| n.mark_preset_saved());
        }
        true
    }
}

fn change(n: &mut FwNode, cmd: u32, b: &[u8]) -> bool {
    match cmd {
        og::CMD_FX_SELECT if b.len() == 12 => {
            let id = u32::from_le_bytes(b[4..8].try_into().unwrap());
            valid_id(id) && n.try_set_slot_effect_id(b[8] as usize, id).is_ok()
        }
        og::CMD_FX_POWER if b.len() == 8 && b[5] <= 1 => {
            n.try_set_slot_power(b[4] as usize, b[5] != 0).is_ok()
        }
        og::CMD_FX_PARAM if b.len() == 16 => {
            let i = b[12] as usize;
            let k = b[13] as usize;
            let id = u32::from_be_bytes(b[4..8].try_into().unwrap());
            let v = f32::from_le_bytes(b[8..12].try_into().unwrap());
            if i >= COUNT
                || k > og::MODEL_SELECT_PARAM_IDX
                || !v.is_finite()
                || v.abs() > 1_000_000.
                || n.dsp.slots[i].effect_id != id
                || og::is_effect_empty(id)
            {
                return false;
            }
            if og::is_amp_mix_effect(id, i)
                && matches!(k, 0 | 6)
                && n.dsp.slots[i].enabled
                && v >= 7.5
                && n.dsp.serial_nam_busy()[k / 6]
            {
                return false;
            }
            n.set_slot_param(i, k, v);
            true
        }
        og::CMD_CHAIN_ORDER if b.len() == 16 && order_valid(&b[4..]) => {
            n.dsp.order.copy_from_slice(&b[4..]);
            n.active_preset[0x78..0x84].copy_from_slice(&b[4..]);
            true
        }
        _ => false,
    }
}
