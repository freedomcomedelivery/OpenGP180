// SPDX-License-Identifier: GPL-3.0-only
//! Bind all three physical inputs to the GP-150 router. Retain the D5
//! controller profile for old pedalboard templates and diagnostic clients.
use super::{
    suite::Outcome::{self, Packet, Reject},
    *,
};
use crate::{
    PresetControlMap,
    fw_node::MidiProcessOutcome,
    midi::{
        MIDI_CC_MAP_COUNT, MidiCcParamMap, MidiDiagSnapshot, MidiLearnState, MidiMessage,
        MidiTransport, STOMP_SLOT_COUNT, StompAssign, bank_pc_to_preset_slot, channel_matches,
        d5::Control, transport_allowed,
    },
};

const DEFAULTS: crate::midi::PresetMidiConfig = ui::default_midi();
// A saved R4 default C still toggles DLY. Its implicit CC20 must not
// steal the D5 parameter control just because new C assignments use Tap.
const R4_DEFAULT_C: StompAssign = {
    let mut c = DEFAULTS.stomps[2];
    c.targets[0].kind = crate::midi::StompTargetKind::BlockBypass as u8;
    c
};

// D5 and GP-150 assign different actions to CC20..27, among others.
// Explicit user mappings always win. Custom profile gives the GP-150
// router exclusive access, except that CC7 can still mute the real MASTER.
fn legacy_cc(n: &FwNode, ch: u8, cc: u8) -> bool {
    let g = &n.global;
    if (g.midi_cc_profile != 0 && cc != 7)
        || (cc != 0 && Control::from_cc(cc).is_none())
        || matches!(
            n.midi_router.learn,
            MidiLearnState::ArmedParam { .. } | MidiLearnState::ArmedStomp { .. }
        )
        || [g.global_cc_vol, g.global_cc_gain, g.global_cc_stomp_mode].contains(&cc)
        || ((80..=82).contains(&cc)
            && n.ctrl_map.ctrl[(cc - 80) as usize]
                != PresetControlMap::default().ctrl[(cc - 80) as usize])
    {
        return false;
    }
    let user_stomp = n.midi_cfg.stomps.iter().enumerate().any(|(i, s)| {
        s.enabled
            && s.trigger_kind == 1
            && s.trigger_num == cc
            && channel_matches(s.midi_ch, ch)
            && *s != DEFAULTS.stomps[i]
            && !(i == 2 && *s == R4_DEFAULT_C)
    });
    let assigned =
        n.midi_cfg.cc_maps.iter().any(|m| {
            m.enabled && (m.cc_num == cc || m.cc_lsb == cc) && channel_matches(m.midi_ch, ch)
        });
    !user_stomp && !assigned
}

impl<H: Platform> Rig<H> {
    pub fn ble_byte(&mut self, p: &mut Player, byte: u8, now: u32) {
        if let Some(msg) = p.ble_message(byte) {
            self.midi_message(p, MidiTransport::Ble, msg, now);
        }
    }
    pub fn trs_byte(&mut self, p: &mut Player, byte: u8, now: u32) {
        if let Some(msg) = p.trs_message(byte) {
            self.midi_message(p, MidiTransport::Trs, msg, now);
        }
    }
    /// Decode one complete channel/realtime event. Messages in a single RX
    /// burst see the preset and assignments selected by previous messages.
    #[inline(never)]
    pub(super) fn midi_message(
        &mut self,
        p: &mut Player,
        port: MidiTransport,
        msg: MidiMessage,
        now: u32,
    ) {
        let mut recall = false;
        H::with(|n| {
            p.source = n.global.midi_in_source;
            p.channel = n.global.midi_channel;
            if !transport_allowed(p.source, port) {
                p.record_channel(port, msg);
                n.midi_router.record_rx(port, msg);
                return;
            }
            match msg {
                MidiMessage::ProgramChange { ch, pgm } => {
                    n.midi_router.record_rx(port, msg);
                    if !channel_matches(p.channel, ch) || pgm as usize >= SLOTS {
                        p.record_channel(port, msg);
                        return;
                    }
                    if n.global.midi_cc_profile == 0 {
                        p.route(port, msg);
                    } else {
                        p.record_channel(port, msg);
                        let i = (bank_pc_to_preset_slot(n.midi_router.bank_msb, pgm) - 1) as u8;
                        if i / 3 == p.bank {
                            p.pick(i % 3, false);
                        } else {
                            p.recall(i / 3, i % 3);
                        }
                        p.mark_applied(port);
                    }
                    if n.global.midi_tx_feedback {
                        let (data, len) = MidiMessage::ProgramChange {
                            ch,
                            pgm: index(p) as u8,
                        }
                        .wire_bytes();
                        p.queue_feedback(data, len);
                        n.midi_router.usb_tx_cnt = n.midi_router.usb_tx_cnt.wrapping_add(1);
                    }
                    recall = true;
                }
                MidiMessage::ControlChange { ch, cc, val } if legacy_cc(n, ch, cc) => {
                    n.midi_router.record_rx(port, msg);
                    if channel_matches(p.channel, ch) {
                        if cc == 0 {
                            n.midi_router.bank_msb = val;
                        }
                        if cc < 32 {
                            n.midi_router.cc_msb_cache[cc as usize] = val;
                        }
                    }
                    p.route(port, msg);
                    if self.last != p.patch() {
                        push(n, &self.last, &p.patch());
                        self.last = p.patch();
                        self.edited = true;
                    }
                }
                _ => {
                    p.record_channel(port, msg);
                    let out = n.process_midi_message(port, msg, now);
                    if out.handled && msg.channel().is_some() {
                        p.mark_applied(port);
                    }
                    self.complete_midi(n, p, out, now);
                    recall = out.switched_preset;
                }
            }
        });
        // Never acquire the board guard recursively (USB, TRS and BLE can
        // all run in one panel interval).
        if recall {
            self.refresh(p);
        }
    }

    fn complete_midi(&mut self, n: &mut FwNode, p: &mut Player, out: MidiProcessOutcome, now: u32) {
        if !out.handled {
            return;
        }
        self.ui.after_midi(n, p, &out);
        if out.dirty_preset && !out.switched_preset {
            self.edited = true;
            self.use_full_dsp[self.active] = true;
            H::set_original(true);
            pull(n, p);
            self.last = p.patch();
        }
        if out.dirty_global {
            self.globals_due = Some(now.wrapping_add(800));
        }
    }

    fn set_midi_globals(&mut self, p: &mut Player, desired: &GlobalSettings) {
        H::brief(|n| {
            let g = &mut n.global;
            let old = *g;
            g.midi_channel = desired.midi_channel;
            g.midi_in_source = desired.midi_in_source;
            g.midi_clock_sync = desired.midi_clock_sync;
            g.midi_tx_feedback = desired.midi_tx_feedback;
            g.midi_cc_profile = desired.midi_cc_profile;
            g.global_cc_vol = desired.global_cc_vol;
            g.global_cc_gain = desired.global_cc_gain;
            g.global_cc_stomp_mode = desired.global_cc_stomp_mode;
            g.setlist_in_cycle = desired.setlist_in_cycle;
            g.auto_save_preset = desired.auto_save_preset;
            if g.startup_view != desired.startup_view {
                g.startup_view = desired.startup_view;
                n.pending_lcd_view_activate = true;
            }
            p.source = g.midi_in_source;
            p.channel = g.midi_channel;
            if *g != old {
                self.globals_due = Some(self.ui.midi_ms().wrapping_add(800));
            }
        })
    }

    fn set_fs_mode(&mut self, p: &mut Player, mode: u8) {
        let now = self.ui.midi_ms();
        H::with(|n| {
            if n.global.footswitch_mode != mode {
                self.ui.mode(n, p, mode, now);
                self.globals_due = Some(now.wrapping_add(800));
            }
        })
    }

    #[inline(never)]
    pub(super) fn suite_midi(
        &mut self,
        p: &mut Player,
        cmd: u32,
        body: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> Outcome {
        match cmd {
            og::CMD_CUSTOM_GLOBAL => {
                let [1, data @ ..] = body else { return Reject };
                if data.len() != GlobalSettings::WIRE_LEN {
                    return Reject;
                }
                let Some(g) = GlobalSettings::decode(data) else {
                    return Reject;
                };
                self.set_midi_globals(p, &g);
                let mut out = [0; GlobalSettings::WIRE_LEN];
                H::brief(|n| n.global.encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_CTRL_MAP => {
                match body {
                    [0] => {}
                    [1, data @ ..] if data.len() == PresetControlMap::WIRE_LEN => {
                        let Some(map) = PresetControlMap::decode(data) else {
                            return Reject;
                        };
                        H::brief(|n| {
                            self.edited |= n.ctrl_map != map;
                            n.ctrl_map = map;
                        });
                    }
                    _ => return Reject,
                }
                let mut out = [0; PresetControlMap::WIRE_LEN];
                H::brief(|n| n.ctrl_map.encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_MIDI_DIAG if body == [0] => {
                let mut out = [0; MidiDiagSnapshot::WIRE_LEN];
                H::brief(|n| n.midi_diag().encode(&mut out));
                send(&out);
            }
            og::CMD_CUSTOM_MIDI_STOMP => {
                match body {
                    [0] => {}
                    [1, i, data @ ..]
                        if (*i as usize) < STOMP_SLOT_COUNT
                            && data.len() == StompAssign::WIRE_LEN =>
                    {
                        let Some(st) = StompAssign::decode(data) else {
                            return Reject;
                        };
                        H::brief(|n| {
                            let target = &mut n.midi_cfg.stomps[*i as usize];
                            self.edited |= *target != st;
                            *target = st;
                        });
                    }
                    [2, mode @ 0..=4, data @ ..]
                        if data.len() == STOMP_SLOT_COUNT * StompAssign::WIRE_LEN =>
                    {
                        let mut all = [StompAssign::zeroed(); STOMP_SLOT_COUNT];
                        for (st, bytes) in
                            all.iter_mut().zip(data.chunks_exact(StompAssign::WIRE_LEN))
                        {
                            let Some(item) = StompAssign::decode(bytes) else {
                                return Reject;
                            };
                            *st = item;
                        }
                        H::brief(|n| {
                            self.edited |= n.midi_cfg.stomps != all;
                            n.midi_cfg.stomps = all;
                        });
                        self.set_fs_mode(p, *mode);
                    }
                    [3, mode @ 0..=4] => self.set_fs_mode(p, *mode),
                    [4, i, pressed @ 0..=1] if (*i as usize) < STOMP_SLOT_COUNT => {
                        let now = self.ui.midi_ms();
                        let switched = H::with(|n| {
                            let out = n.trigger_stomp_slot(*i as usize, *pressed != 0, None, now);
                            self.complete_midi(n, p, out, now);
                            out.switched_preset
                        });
                        if switched {
                            self.refresh(p);
                        }
                    }
                    _ => return Reject,
                }
                let mut out = [0; 1 + STOMP_SLOT_COUNT * StompAssign::WIRE_LEN];
                H::with(|n| {
                    out[0] = n.global.footswitch_mode;
                    for (st, bytes) in n
                        .midi_cfg
                        .stomps
                        .iter()
                        .zip(out[1..].chunks_exact_mut(StompAssign::WIRE_LEN))
                    {
                        st.encode(bytes);
                    }
                });
                send(&out);
            }
            og::CMD_CUSTOM_MIDI_CC_MAP => {
                match body {
                    [0] => {}
                    [1, i, data @ ..]
                        if (*i as usize) < MIDI_CC_MAP_COUNT
                            && data.len() == MidiCcParamMap::WIRE_LEN =>
                    {
                        let Some(map) = MidiCcParamMap::decode(data) else {
                            return Reject;
                        };
                        H::brief(|n| {
                            let target = &mut n.midi_cfg.cc_maps[*i as usize];
                            self.edited |= *target != map;
                            *target = map;
                        });
                    }
                    [2, data @ ..]
                        if data.len() == MIDI_CC_MAP_COUNT * MidiCcParamMap::WIRE_LEN =>
                    {
                        let mut maps = [MidiCcParamMap::zeroed(); MIDI_CC_MAP_COUNT];
                        for (map, bytes) in maps
                            .iter_mut()
                            .zip(data.chunks_exact(MidiCcParamMap::WIRE_LEN))
                        {
                            let Some(item) = MidiCcParamMap::decode(bytes) else {
                                return Reject;
                            };
                            *map = item;
                        }
                        H::brief(|n| {
                            self.edited |= n.midi_cfg.cc_maps != maps;
                            n.midi_cfg.cc_maps = maps;
                        });
                    }
                    [3, args @ ..] => {
                        let state = match *args {
                            [0] => MidiLearnState::Idle,
                            [1, slot] if (slot as usize) < STOMP_SLOT_COUNT => {
                                MidiLearnState::ArmedStomp { slot }
                            }
                            [2, map_idx, block_slot, param_idx]
                                if (map_idx as usize) < MIDI_CC_MAP_COUNT
                                    && ((block_slot as usize) < COUNT
                                        || block_slot >= MidiCcParamMap::SLOT_GLOBAL_PARAM)
                                    && (param_idx as usize) < og::MAX_SLOT_PARAMS =>
                            {
                                MidiLearnState::ArmedParam {
                                    map_idx,
                                    block_slot,
                                    param_idx,
                                }
                            }
                            _ => return Reject,
                        };
                        H::brief(|n| n.midi_router.learn = state);
                    }
                    _ => return Reject,
                }
                let mut out =
                    [0; MidiLearnState::WIRE_LEN + MIDI_CC_MAP_COUNT * MidiCcParamMap::WIRE_LEN];
                H::with(|n| {
                    let mut learn = [0; MidiLearnState::WIRE_LEN];
                    n.midi_router.learn.encode(&mut learn);
                    out[..learn.len()].copy_from_slice(&learn);
                    for (map, bytes) in n
                        .midi_cfg
                        .cc_maps
                        .iter()
                        .zip(out[learn.len()..].chunks_exact_mut(MidiCcParamMap::WIRE_LEN))
                    {
                        map.encode(bytes);
                    }
                });
                send(&out);
            }
            _ => return Reject,
        }
        Packet
    }
}
