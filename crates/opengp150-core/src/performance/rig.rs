// SPDX-License-Identifier: GPL-3.0-only
//! The OpenGP150 LCD and the D5 transport share one working bank in FwNode.
//! Only the committed copies and the D5 compatibility selector live here.
//! The platform supplies bounded engine access and verified NOR transfers.
use super::{
    player::{Bank, COUNT, INLINE, PATCH_BYTES, PRESETS, Patch, Player, RECORD, SLOTS, SNAP},
    ui::{self, Telemetry, Ui},
};
use crate as og;
use crate::{
    BlockParamDesc, GlobalSettings, PRESET_LEN, PresetScenes,
    bt_proto::crc32_ieee,
    fw_node::{FwNode, PresetHeader, PresetSnapshot, PresetWriter},
    lcd_ui::LcdSink,
    panel::Events,
};
use crate::{PresetControlMap, midi::PresetMidiConfig};

pub mod library;
mod midi;
mod setlist;
mod storage;
mod suite;
pub use storage::{SECTORS, used_bytes, valid_record};
pub use suite::Editor;

pub const DETAIL_SIZE: usize = 4096;
pub const ROOT_SIZE: usize = RECORD + 4 + SLOTS + 1;
type Directory = [u8; SLOTS + 1]; // slot copy selectors, then global detail ID + 1

pub fn valid_directory(extra: &[u8]) -> bool {
    let slots = match extra.get(..4) {
        Some(b"OGE1") => INLINE,
        Some(b"OGE2") => SLOTS,
        _ => return false,
    };
    if extra.len() != 5 + slots || extra[4 + slots] as usize > 2 * slots {
        return false;
    }
    let refs = &extra[4..4 + slots];
    if refs[..INLINE].iter().any(|&r| r > 3) || refs[INLINE..].iter().any(|&r| r > 2) {
        return false;
    }
    // For extended slots the global pointer must never pin the other
    // copy. An import moves both references together when they coincide.
    let gp = extra[4 + slots] as usize;
    gp <= 2 * INLINE || refs[(gp - 1) / 2] == 1 + ((gp - 1) % 2) as u8
}

/// `brief` protects small bounded snapshots. `with` allows a full preset
/// change without keeping the audio IRQ masked for the whole operation.
/// Storage operations happen outside both critical sections.
pub trait Platform {
    const PRESET_ID: u16;
    fn with<R>(f: impl FnOnce(&mut FwNode) -> R) -> R;
    fn brief<R>(f: impl FnOnce(&mut FwNode) -> R) -> R;
    fn set_original(enabled: bool);
    fn original() -> bool;
    fn busy_blocks() -> u32;
    fn limited() -> bool;
    fn telemetry() -> Telemetry;
    fn brightness(percent: u8);
    fn read_detail(id: u8, data: &mut [u8; DETAIL_SIZE]) -> bool;
    fn write_detail(id: u8, data: &[u8; DETAIL_SIZE]) -> bool;
    fn valid_nam(data: &[u8]) -> bool {
        og::nam::NamA2LiteEngine::zeroed()
            .decode_opnm_deferred(data)
            .is_ok()
    }
    fn read_asset(_key: usize, _copy: u8, _offset: usize, _dst: &mut [u8]) -> bool {
        false
    }
    fn write_asset(_key: usize, _copy: u8, _header: &[u8; 128], _data: &[u8]) -> bool {
        false
    }
    fn commit(root: &[u8], generation: Option<u32>) -> bool;
}

const CAT: [usize; COUNT] = [5, 0, 1, 2, 4, 6, 7, 8, 9, 10, 3, 11];
#[derive(Clone, Copy)]
struct Sound {
    ctrl: PresetControlMap,
    midi: PresetMidiConfig,
    preset: PresetSnapshot,
    original: bool,
}
impl Sound {
    fn load_patch(&mut self, device_id: u16, patch: &Patch, idx: usize, bpm: u8, original: bool) {
        self.original = original;
        let bank = (idx / 3 + 1) as u8;
        let mut name = [b'0' + bank / 10; 11];
        name[1] = b'0' + bank % 10;
        name[2] = b'A' + (idx % 3) as u8;
        name[3..].copy_from_slice([b" CLEAN  ", b" CRUNCH ", b" LEAD   "][idx % 3]);
        let mut writer = PresetWriter::new(
            &mut self.preset.raw,
            device_id,
            PresetHeader::Standalone,
            &name[usize::from(bank < 10)..],
            bpm as u16,
            &patch.order,
        );
        for (i, cat) in CAT.into_iter().enumerate() {
            let id = og::effect_id_for_model(
                cat,
                match i {
                    1 => 1,
                    6 => og::EqModel::Tilt as usize,
                    8 => og::DlyModel::DualPingPong as usize,
                    _ => 0,
                },
            );
            let mut params = og::default_params_for_effect(id, i);
            for k in 0..3 {
                if let Some(desc) = knob_desc(i, id, k) {
                    params[desc.param_idx as usize] =
                        og::norm_to_param(desc, percent(patch, i, k) as f32 / 100.);
                }
            }
            writer.block(i, patch.enabled & (1 << i) != 0, id, 0, &params);
        }
        self.preset.scenes = PresetScenes::from_preset_bytes(&self.preset.raw);
    }

    /// Translate GP-150 slot numbers to the GP-180 effect keys, keeping the
    /// signal order, routes and every parameter (including the V9 extension).
    /// The three D5 controls per block are a projection for MIDI only.
    fn factory(&mut self, n: &FwNode, device_id: u16, name: &[u8]) -> Patch {
        self.original = true;
        let mut patch = PRESETS[0];
        patch.order = n
            .dsp
            .order
            .map(|src| CAT.iter().position(|&i| i == src as usize).unwrap() as u8);
        let mut writer = PresetWriter::new(
            &mut self.preset.raw,
            device_id,
            PresetHeader::Standalone,
            name,
            n.dsp.tempo_bpm,
            &patch.order,
        );
        for (i, src) in CAT.into_iter().enumerate() {
            let slot = &n.dsp.slots[src];
            writer.block(
                i,
                slot.enabled,
                slot.effect_id,
                n.dsp.routes[src],
                &slot.params,
            );
            project_block(n, &mut patch, i, src);
        }
        self.preset.scenes = PresetScenes::from_preset_bytes(&self.preset.raw);
        patch
    }
}
fn percent(p: &Patch, i: usize, k: usize) -> u8 {
    if k == 0 {
        p.params[i]
    } else {
        p.local[k - 1][i]
    }
}
fn knob_desc(i: usize, id: u32, k: usize) -> Option<&'static BlockParamDesc> {
    if og::is_effect_empty(id) || (i == SNAP as usize && og::effect_category_from_id(id, i) == 3) {
        return None;
    }
    let cat = og::effect_category_from_id(id, i);
    let model = og::effect_model_from_id(id, i);
    let list = og::effect_param_descs(id, i);
    let picks = match cat {
        9 => [0, 2, 1],
        4 => [0, 4, 11],
        5 => [0, 3, 1],
        _ => [0, 1, 2],
    };
    let valid = |d: &&BlockParamDesc| !og::is_model_select_param(cat, model, d.param_idx as usize);
    let mut fallback = list
        .iter()
        .filter(valid)
        .filter(|d| !picks.contains(&(d.param_idx as usize)));
    let mut chosen = None;
    for &pick in &picks[..=k] {
        chosen = list
            .iter()
            .filter(valid)
            .find(|d| d.param_idx as usize == pick)
            .or_else(|| fallback.next());
    }
    chosen
}
fn push(n: &mut FwNode, before: &Patch, patch: &Patch) {
    if patch.order != before.order {
        n.dsp.order = patch.order;
        n.active_preset[0x78..0x84].copy_from_slice(&patch.order);
    }
    for i in 0..COUNT {
        if (before.enabled ^ patch.enabled) & (1 << i) != 0 {
            n.set_slot_power(i, patch.enabled & (1 << i) != 0);
        }
        for k in 0..3 {
            let v = percent(patch, i, k);
            if v != percent(before, i, k)
                && let Some(d) = knob_desc(i, n.dsp.slots[i].effect_id, k)
            {
                n.set_slot_param(
                    i,
                    d.param_idx as usize,
                    og::norm_to_param(d, v as f32 / 100.),
                );
            }
        }
    }
}
fn pull(n: &FwNode, p: &mut Player) {
    let patch = p.patch_mut();
    patch.order = n.dsp.order;
    for i in 0..COUNT {
        project_block(n, patch, i, i);
    }
}
fn project_block(n: &FwNode, patch: &mut Patch, i: usize, src: usize) {
    let slot = &n.dsp.slots[src];
    patch.enabled = (patch.enabled & !(1 << i)) | ((slot.enabled as u16) << i);
    for k in 0..3 {
        if let Some(d) = knob_desc(i, slot.effect_id, k) {
            let target = n.dsp.param_target(src, d.param_idx as usize);
            let v = (og::param_to_norm(d, target) * 100. + 0.5) as u8;
            if k == 0 {
                patch.params[i] = v;
            } else {
                patch.local[k - 1][i] = v;
            }
        }
    }
}
fn index(p: &Player) -> usize {
    3 * p.bank as usize + p.preset as usize
}

pub struct Rig<H> {
    platform: core::marker::PhantomData<H>,
    detail: [u8; DETAIL_SIZE],
    library: library::Library,
    lists: [Option<(u8, u32)>; og::SETLIST_COUNT],
    ui: Ui,
    // Raw presets and scenes are in FwNode's shared working bank. Only
    // the D5 compatibility-path selection is specific to this panel.
    use_full_dsp: [bool; SLOTS],
    saved: [Sound; SLOTS],
    active: usize,
    full: bool,
    last: Patch,
    refs: Directory,
    merged: u128,
    redraw: u32,
    backlight: u8,
    // Capture real edits once. Live expression, clock and diagnostics must
    // never schedule NOR writes or mutate a queued parameter snapshot.
    edited: bool,
    pending: Option<(usize, Patch, u32)>,
    draft: Sound,
    globals_due: Option<u32>,
    pub saves: [u32; 3],
}
impl<H: Platform> Rig<H> {
    /// Static initializer so neither the banks nor the UI consume interrupt stack.
    pub const EMPTY: Self = Self {
        platform: core::marker::PhantomData,
        detail: [0; DETAIL_SIZE],
        library: library::Library::EMPTY,
        lists: [None; og::SETLIST_COUNT],
        ui: Ui::new(),
        use_full_dsp: [false; SLOTS],
        saved: [Sound {
            ctrl: PresetControlMap::zeroed(),
            midi: PresetMidiConfig::zeroed(),
            preset: PresetSnapshot {
                raw: [0; PRESET_LEN],
                scenes: PresetScenes::zeroed(),
            },
            original: false,
        }; SLOTS],
        active: 0,
        full: true,
        last: PRESETS[0],
        refs: [0; SLOTS + 1],
        merged: 0,
        redraw: 0,
        backlight: 0,
        edited: false,
        pending: None,
        draft: Sound {
            ctrl: PresetControlMap::zeroed(),
            midi: PresetMidiConfig::zeroed(),
            preset: PresetSnapshot {
                raw: [0; PRESET_LEN],
                scenes: PresetScenes::zeroed(),
            },
            original: false,
        },
        globals_due: None,
        saves: [0; 3],
    };

    pub fn boot(&mut self, p: &mut Player, extra: &[u8]) {
        let this = self;
        this.library.mount::<H>();
        this.load_lists();
        this.draft.ctrl = PresetControlMap::default();
        this.draft.midi = ui::default_midi();
        for sound in &mut this.saved {
            sound.ctrl = this.draft.ctrl;
            sound.midi = this.draft.midi;
        }
        this.active = index(p);
        this.last = p.patch();
        this.full = true;
        for i in 0..INLINE {
            if extra.get(4 + i).copied().unwrap_or(0) == 0 {
                continue;
            }
            this.saved[i].load_patch(
                H::PRESET_ID,
                &p.bank_data((i / 3) as u8)[i % 3],
                i,
                p.bpm,
                true,
            );
        }
        this.load_extra(p, extra);
        H::with(|n| {
            this.seed(n, p);
            this.last = p.patch();
            for i in 0..this.saved.len() {
                this.stage(n, i);
            }
            this.activate(n, this.active);
            ui::init_jacks(&mut n.global);
            n.global.cpu_mode = n.global.cpu_mode.min(2);
            n.global.usb_charge = n.global.usb_charge.min(1);
            ui::sync_globals(n, p);
            n.pending_lcd_view_activate = n.global.startup_view == og::STARTUP_VIEW_CUSTOM;
            if extra.is_empty() {
                this.ui.home();
                n.global.footswitch_mode = 0;
            }
        });
    }

    /// Mirror the GP-150 factory sequence, including the original bank label.
    /// Never reseed a user save or a D5 import.
    fn seed(&mut self, n: &mut FwNode, p: &mut Player) {
        const PUNKY: usize = 0; // P001 = 1A
        let clean = self.draft.factory(n, H::PRESET_ID, b"OpenGP150 Bank");
        for i in PUNKY + 1..self.saved.len() {
            if self.refs[i] == 0 {
                self.saved[i] = self.draft;
                p.seed(i, clean);
            }
        }
        if self.refs[PUNKY] == 0 {
            n.configure_punky();
            let patch = self.saved[PUNKY].factory(n, H::PRESET_ID, b"Punky");
            p.seed(PUNKY, patch);
        }
    }

    fn stage(&mut self, n: &mut FwNode, idx: usize) {
        self.saved[idx].preset.stage(n, idx as u16 + 1);
        n.bank_ctrl_maps_mut()[idx + 1] = self.saved[idx].ctrl;
        n.bank_midi_cfgs_mut()[idx + 1] = self.saved[idx].midi;
        self.use_full_dsp[idx] = self.saved[idx].original;
    }

    fn activate(&mut self, n: &mut FwNode, idx: usize) {
        self.active = idx;
        n.ctrl_map = n.bank_ctrl_maps_mut()[idx + 1];
        n.midi_cfg = n.bank_midi_cfgs_mut()[idx + 1];
        n.recall_working_sound(idx as u16 + 1);
        H::set_original(self.use_full_dsp[idx]);
    }

    pub fn refresh(&mut self, p: &mut Player) {
        let idx = index(p);
        let mask = core::mem::take(&mut p.recall_mask);
        let replaced = core::mem::take(&mut p.replaced) & !core::mem::take(&mut self.merged);
        if replaced != 0 {
            for i in 0..self.saved.len() {
                if replaced & (1 << i) != 0 {
                    self.saved[i].load_patch(
                        H::PRESET_ID,
                        &p.bank_data((i / 3) as u8)[i % 3],
                        i,
                        p.bpm,
                        false,
                    );
                }
            }
        }
        let activate = idx != self.active || mask & (1 << idx) != 0;
        if activate || mask != 0 {
            if self.pending.is_some_and(|(i, _, _)| mask & (1 << i) != 0) {
                // Explicit recall or BLE replacement wins over a stale edit.
                self.pending = None;
            }
            if activate {
                self.edited = false;
            }
            H::with(|n| {
                if activate
                    && n.active_slot as usize == self.active + 1
                    && (mask | replaced) & (1 << self.active) == 0
                {
                    n.cache_active_sound();
                    let ctrl = n.ctrl_map;
                    let midi = n.midi_cfg;
                    n.bank_ctrl_maps_mut()[self.active + 1] = ctrl;
                    n.bank_midi_cfgs_mut()[self.active + 1] = midi;
                }
                for i in 0..self.saved.len() {
                    if mask & (1 << i) != 0 {
                        self.stage(n, i);
                    }
                }
                if activate {
                    self.activate(n, idx);
                    self.full = true;
                }
            });
        }
        if !activate && self.last != p.patch() {
            self.edited = true;
            H::with(|n| push(n, &self.last, &p.patch()));
        }
        p.native_slot = H::brief(|n| {
            let id = n.dsp.slots[SNAP as usize].effect_id;
            !og::is_effect_empty(id) && og::effect_category_from_id(id, SNAP as usize) == 3
        });
        self.last = p.patch();
    }
    #[inline(never)]
    pub fn control(&mut self, p: &mut Player, e: Events, knobs: [i8; 4], ms: u32) {
        let changed = e.rising | e.falling | e.hold != 0 || knobs != [0; 4];
        if !changed {
            H::brief(|n| self.ui.input(n, p, e, knobs, ms));
        } else {
            H::with(|n| {
                // Browsing must not switch an imported D5 sound to the
                // full graph or quantise the MIDI projection.
                let old = n.preset_snapshot();
                let assignments = (n.ctrl_map, n.midi_cfg);
                let settings = self.ui.settings_page();
                let global = n.global;
                let drum = (p.style, p.bpm, p.drum_level);
                self.ui.input(n, p, e, knobs, ms);
                if (settings && global != n.global) || drum != (p.style, p.bpm, p.drum_level) {
                    self.globals_due = Some(ms.wrapping_add(800));
                }
                if self.active == index(p) {
                    // Applying EXP settings also applies a live position.
                    let edited = !settings && !old.matches(n);
                    self.edited |=
                        edited || self.last != p.patch() || assignments != (n.ctrl_map, n.midi_cfg);
                    if self.last != p.patch() {
                        push(n, &self.last, &p.patch());
                    }
                    if edited {
                        self.use_full_dsp[self.active] = true;
                        H::set_original(true);
                        pull(n, p);
                    }
                    self.last = p.patch();
                }
            });
        }
        self.refresh(p);
        self.run_setlist(p, ms);
    }
    pub fn frame(&mut self, p: &Player, surface: &mut impl LcdSink, peak: u8, now: u32) {
        let pct = H::brief(|n| n.global.lcd_brightness);
        if self.backlight != pct {
            H::brightness(pct);
            self.backlight = pct;
        }
        self.redraw = self.redraw.wrapping_add(1);
        H::brief(|n| {
            self.ui.snapshot(
                n,
                p,
                now,
                peak,
                !self.saved[self.active].maps_match(n)
                    || !self.saved[self.active].preset.matches(n)
                        && (n.preset_dirty()
                            || self.saved[self.active].preset.scenes != n.active_scenes),
            )
        });
        self.ui.draw(surface, self.full, H::telemetry());
        self.full = false;
    }

    /// Read-only USB check of the last committed graph and live controls.
    /// Hash outside the engine guard. No flash commands or DSP mutations.
    pub fn preset_report(&self, p: &Player) -> [u32; 12] {
        let idx = self.active;
        let snapshot = &self.saved[idx].preset;
        let mut scenes = [0; PresetScenes::WIRE_LEN];
        snapshot.scenes.encode(&mut scenes);
        let mut patch = [0; PATCH_BYTES];
        p.bank_data(p.bank)[p.preset as usize].write_midi(&mut patch);
        let mut v = [0; 12];
        v[0] = u32::from_le_bytes(*b"OGD1");
        v[1] = u32::from_le_bytes([p.bank, p.preset, idx as u8 + 1, SLOTS as u8]);
        v[2] = crc32_ieee(&snapshot.raw);
        v[3] = crc32_ieee(&scenes);
        v[4] = crc32_ieee(&patch);
        p.patch().write_midi(&mut patch);
        v[5] = crc32_ieee(&patch);
        v[6] = u32::from_le_bytes([
            self.refs[idx],
            self.saved[idx].original as u8,
            p.patch().output,
            p.write_error as u8,
        ]);
        v[7] = p.status();
        for (word, src) in v[8..]
            .iter_mut()
            .zip(snapshot.raw[0x2c..0x3c].chunks_exact(4))
        {
            *word = u32::from_le_bytes(src.try_into().unwrap());
        }
        v
    }

    pub fn report(&self, p: &Player) -> [u32; 12] {
        let mut v = [0u32; 12];
        v[0] = u32::from_le_bytes(*b"OGD1");
        v[1] = u32::from_le_bytes([
            self.ui.page_id(),
            self.ui.mode_index(),
            0,
            0, // Reserved in USB diagnostic revision 0407.
        ]);
        v[2] = u32::from_le_bytes([p.bank, p.preset, p.selected, p.panel_page()]);
        v[3] = self.redraw;
        v[4] = H::busy_blocks();
        H::brief(|n| {
            v[5] = u32::from_le_bytes([
                n.active_scenes.active_scene,
                n.tuner.enabled as u8,
                H::telemetry().usb_loop_status,
                H::original() as u8,
            ]);
            v[6] = n.dsp.slots[p.selected as usize].effect_id;
            v[7] = n.dsp.slots[p.selected as usize].params[0].to_bits();
            v[8] = n.active_slot as u32;
            v[9] = u32::from_le_bytes([n.global.output_vol, self.backlight, 0, H::limited() as u8]);
            v[10] = n.dsp.tempo_bpm as u32;
            v[11] = n.tuner.freq_hz.to_bits();
        });
        v
    }
}

const MIDI: usize = GL + GlobalSettings::WIRE_LEN;
const _: () = assert!(MIDI + PATCH_BYTES <= CHECK);
const SC: usize = 8 + PRESET_LEN;
const GL: usize = SC + PresetScenes::WIRE_LEN;
const CHECK: usize = DETAIL_SIZE - 4;
impl<H: Platform> Rig<H> {
    fn load_extra(&mut self, p: &mut Player, extra: &[u8]) {
        if !valid_directory(extra) {
            return;
        }
        let count = extra.len() - 5;
        self.refs[..count].copy_from_slice(&extra[4..4 + count]);
        self.refs[SLOTS] = extra[4 + count];
        // Reads never borrow FwNode. The audio IRQ is not yet enabled.
        let data = &mut self.detail;
        for (i, &copy) in self.refs[..count].iter().enumerate() {
            if copy == 3 {
                self.saved[i].original = false;
                continue;
            }
            if copy == 0 {
                continue;
            }
            let id = i as u8 * 2 + copy - 1;
            let valid = H::read_detail(id, data);
            if valid && &data[..4] == b"OGP1" {
                if let Some(patch) = self.saved[i].restore(data) {
                    p.seed(i, patch);
                    continue;
                }
                p.write_error = true;
                continue;
            }
            if i >= INLINE {
                let patch = valid
                    .then(|| Patch::from_midi(&data[MIDI..MIDI + PATCH_BYTES]))
                    .flatten();
                if let Some(patch) = patch {
                    p.seed(i, patch);
                } else {
                    p.write_error = true;
                }
                if patch.is_none() || data[6] == 1 {
                    // D5 imports carry the MIDI projection only. Missing
                    // details fall back to a playable graph without writes.
                    self.saved[i].load_patch(
                        H::PRESET_ID,
                        &p.bank_data((i / 3) as u8)[i % 3],
                        i,
                        p.bpm,
                        false,
                    );
                    continue;
                }
            }
            let Some(scenes) = valid.then(|| PresetScenes::decode(&data[SC..GL])).flatten() else {
                p.write_error = true;
                if i >= INLINE {
                    self.saved[i].load_patch(
                        H::PRESET_ID,
                        &p.bank_data((i / 3) as u8)[i % 3],
                        i,
                        p.bpm,
                        false,
                    );
                }
                continue;
            };
            self.saved[i].preset.raw.copy_from_slice(&data[8..SC]);
            self.saved[i].preset.scenes = scenes;
            self.saved[i].original = data[5] != 0;
        }
        let gp = self.refs[SLOTS];
        if gp > 0
            && H::read_detail(gp - 1, data)
            && let Some(global) = storage::globals(data)
        {
            H::with(|n| n.global = global);
        }
    }

    fn publish(bytes: &[u8], refs: &Directory, expected: Option<u32>) -> bool {
        let mut root = [0; ROOT_SIZE];
        root[..RECORD].copy_from_slice(bytes);
        // Keep the smaller directory until an extended slot is first written.
        let old = bytes[14] < (INLINE / 3) as u8 && refs[INLINE..SLOTS].iter().all(|&v| v == 0);
        let n = if old { INLINE } else { SLOTS };
        root[RECORD..RECORD + 4].copy_from_slice(if old { b"OGE1" } else { b"OGE2" });
        root[RECORD + 4..RECORD + 4 + n].copy_from_slice(&refs[..n]);
        root[RECORD + 4 + n] = refs[SLOTS];
        H::commit(&root[..RECORD + 5 + n], expected)
    }

    fn inactive(refs: &Directory, dest: usize) -> u8 {
        let start = 2 * dest as u8;
        start + u8::from(refs[dest] == 1 || refs[SLOTS] == start + 1)
    }

    fn stage_detail(id: u8, data: &mut [u8; DETAIL_SIZE]) -> bool {
        data[..4].copy_from_slice(b"OGEF");
        data[4] = id;
        let crc = crc32_ieee(&data[..2044]);
        data[2044..2048].copy_from_slice(&crc.to_le_bytes());
        H::write_detail(id, data)
    }

    pub fn import(
        &mut self,
        expected: u32,
        data: &[u8],
        bank: u8,
        previous: &Bank,
        patches: &Bank,
        mask: u8,
    ) -> bool {
        if data.len() != RECORD || bank as usize >= SLOTS / 3 || mask & !7 != 0 {
            return false;
        }
        let mut next = self.refs;
        let mut merged = 0u128;
        for (slot, patch) in patches.iter().enumerate() {
            if mask & (1 << slot) == 0 {
                continue;
            }
            let i = 3 * bank as usize + slot;
            if matches!(self.refs[i], 1 | 2) {
                let old = 2 * i as u8 + self.refs[i] - 1;
                if !H::read_detail(old, &mut self.detail) {
                    return false;
                }
                if &self.detail[..4] == b"OGP1" || self.detail[6] != 1 {
                    let id = Self::inactive(&next, i);
                    let mut sound = self.saved[i];
                    sound.merge_projection(&previous[slot], patch);
                    if !self.write_graph(id, &sound, patch, false) {
                        return false;
                    }
                    if next[SLOTS] == old + 1 {
                        next[SLOTS] = id + 1;
                    }
                    next[i] = 1 + id % 2;
                    merged |= 1 << i;
                    continue;
                }
            }
            if i < INLINE {
                next[i] = 3;
                continue;
            }
            // Each changed projection goes to its own inactive sector.
            // Only the final generation-checked root publishes the bank.
            let id = Self::inactive(&next, i);
            let buf = &mut self.detail;
            let gp = next[SLOTS];
            if gp != 0 && (gp - 1) as usize / 2 == i {
                if !H::read_detail(gp - 1, buf) {
                    return false;
                }
                let Some(global) = storage::globals(buf) else {
                    return false;
                };
                global.encode((&mut buf[GL..MIDI]).try_into().unwrap());
                buf[..GL].fill(0);
                buf[MIDI..].fill(0);
                next[SLOTS] = id + 1;
            } else {
                buf.fill(0);
            }
            buf[6] = 1;
            patch.write_midi(&mut buf[MIDI..MIDI + PATCH_BYTES]);
            if !Self::stage_detail(id, buf) {
                return false;
            }
            next[i] = 1 + id % 2;
        }
        if !Self::publish(data, &next, Some(expected)) {
            return false;
        }
        self.refs = next;
        self.merged = merged;
        for slot in 0..3 {
            let i = bank as usize * 3 + slot;
            if merged & (1 << i) != 0 {
                self.saved[i].merge_projection(&previous[slot], &patches[slot]);
            }
        }
        true
    }

    pub fn save(&mut self, p: &mut Player, now: u32) -> bool {
        self.pending = None;
        self.edited = false;
        let ok = self.persist(p);
        if ok {
            self.globals_due = None;
        }
        let selected = p.selected;
        p.saved(ok);
        if ok {
            // Recall reloads the saved sound but the current editor stays open.
            p.selected = selected;
        }
        self.ui.saved(p, ok, now);
        self.refresh(p);
        ok
    }

    #[inline(never)]
    fn persist(&mut self, p: &Player) -> bool {
        if !p.can_save() {
            return false;
        }
        let dest = 3 * p.target_bank as usize + p.slot as usize;
        let sound = H::brief(|n| Sound::capture(n, self.use_full_dsp[self.active]));
        let ok = self.write(dest, &sound, &p.record(), p.patch(), p.save_open);
        if ok {
            H::with(|n| n.mark_preset_saved());
        }
        ok
    }

    /// Called after validation in the foreground, outside all node borrows.
    /// Same 600/800 ms quiet periods as the GP-150. Flush the previous
    /// slot on change, even when a different bank has already been loaded.
    #[inline(never)]
    pub fn background(&mut self, p: &mut Player, now: u32, mounted: bool) {
        let auto = H::brief(|n| n.global.auto_save_preset);
        if !auto {
            self.pending = None;
        }
        let edited = core::mem::take(&mut self.edited);
        if !mounted || p.commit || p.save_open {
            return;
        }
        self.library.background::<H>(p, now);
        if self.pending.is_some_and(|(i, _, _)| i != self.active) {
            self.flush(p, true);
        }
        if auto && edited {
            self.pending = None;
            if p.can_save()
                && H::brief(|n| {
                    !self.saved[self.active].preset.matches(n)
                        || !self.saved[self.active].maps_match(n)
                        || p.patch() != p.bank_data(p.bank)[p.preset as usize]
                })
            {
                H::brief(|n| self.draft = Sound::capture(n, self.use_full_dsp[self.active]));
                self.pending = Some((self.active, p.patch(), now.wrapping_add(600)));
            }
        }
        let due = |end| now.wrapping_sub(end) < 0x8000_0000;
        if self.pending.is_some_and(|(_, _, end)| due(end)) {
            self.flush(p, true);
        } else if self.globals_due.is_some_and(due) && self.pending.is_none() {
            self.flush(p, false);
        }
    }

    fn flush(&mut self, p: &mut Player, save_sound: bool) {
        self.globals_due = None;
        let patch = self.pending.take().map(|(i, patch, _)| (i, patch));
        debug_assert_eq!(save_sound, patch.is_some());
        let idx = patch.map_or(self.active, |(i, _)| i);
        // A settings-only commit carries the SAVED graph, never a dirty
        // scene or the current expression position. Keep the existing OGE1
        // two-copy journal and its shared reference to global settings.
        let sound = if save_sound {
            self.draft
        } else {
            self.saved[idx]
        };
        let record = p.background_record(patch);
        let ok = self.write(
            idx,
            &sound,
            &record,
            patch.map_or(p.bank_data((idx / 3) as u8)[idx % 3], |(_, v)| v),
            false,
        );
        let count = if !ok { 2 } else { usize::from(!save_sound) };
        self.saves[count] = self.saves[count].wrapping_add(1);
        if ok {
            p.published(&record, patch);
            if save_sound && idx == self.active {
                H::with(|n| n.mark_preset_saved());
            }
        } else {
            p.write_error = true;
        }
    }

    #[inline(never)]
    fn write(
        &mut self,
        dest: usize,
        sound: &Sound,
        record: &[u8; RECORD],
        patch: Patch,
        rename: bool,
    ) -> bool {
        let mut next = self.refs;
        let id = Self::inactive(&next, dest);
        next[dest] = 1 + id % 2;
        next[SLOTS] = id + 1;
        if !self.write_graph(id, sound, &patch, rename) || !Self::publish(record, &next, None) {
            return false;
        }
        self.refs = next;
        self.saved[dest] = *sound;
        self.saved[dest]
            .preset
            .raw
            .copy_from_slice(storage::raw(&mut self.detail));
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{boxed::Box, cell::RefCell};
    mod suite_tests {
        include!("rig/suite_tests.rs");
    }

    mod midi_tests {
        include!("rig/midi_tests.rs");
    }
    pub(super) struct Board;
    struct Nor {
        root: [u8; ROOT_SIZE],
        details: [[u8; DETAIL_SIZE]; SECTORS],
        fail: bool,
    }
    std::thread_local! {
        static NODE:RefCell<Box<FwNode>>=RefCell::new(Box::new(FwNode::new_for_device(og::Device::Gp180)));
        static NOR:RefCell<Nor>=const {RefCell::new(Nor{root:[0;ROOT_SIZE],details:[[0;DETAIL_SIZE];SECTORS],fail:false})};
    }
    impl Platform for Board {
        const PRESET_ID: u16 = og::Device::Gp180.profile().preset_id;
        fn with<R>(f: impl FnOnce(&mut FwNode) -> R) -> R {
            NODE.with_borrow_mut(|n| f(n))
        }
        fn brief<R>(f: impl FnOnce(&mut FwNode) -> R) -> R {
            Self::with(f)
        }
        fn set_original(_: bool) {}
        fn original() -> bool {
            true
        }
        fn busy_blocks() -> u32 {
            0
        }
        fn limited() -> bool {
            false
        }
        fn telemetry() -> Telemetry {
            Telemetry::default()
        }
        fn brightness(_: u8) {}
        fn read_detail(id: u8, data: &mut [u8; DETAIL_SIZE]) -> bool {
            NOR.with_borrow(|flash| *data = flash.details[id as usize]);
            valid_record(id, data)
        }
        fn write_detail(id: u8, data: &[u8; DETAIL_SIZE]) -> bool {
            NOR.with_borrow_mut(|flash| flash.details[id as usize] = *data);
            true
        }
        fn commit(root: &[u8], _: Option<u32>) -> bool {
            NOR.with_borrow_mut(|flash| {
                if flash.fail {
                    return false;
                }
                flash.root.fill(0);
                flash.root[..root.len()].copy_from_slice(root);
                true
            })
        }
    }
    pub(super) fn boot() -> (Rig<Board>, Player) {
        Board::with(|n| {
            n.seed_opening_preset = false;
            n.init_defaults();
            ui::configure(n);
        });
        let mut p = Player::new();
        let mut r = Rig::<Board>::EMPTY;
        let root = NOR.with_borrow(|flash| flash.root);
        let saved = p.restore(&root[..RECORD]);
        let size = if &root[RECORD..RECORD + 4] == b"OGE1" {
            RECORD + 14
        } else {
            ROOT_SIZE
        };
        r.boot(&mut p, if saved { &root[RECORD..size] } else { &[] });
        p.loaded = 0;
        (r, p)
    }
    #[test]
    fn all_addresses_persist_and_bank_import_cannot_lose_global_settings() {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                let (mut r, mut p) = boot();
                Board::with(|n| n.global.cpu_mode = 1);
                for i in 0..99u8 {
                    p.recall(i / 3, i % 3);
                    r.refresh(&mut p);
                    p.patch_mut().output = i;
                    r.refresh(&mut p);
                    assert!(r.save(&mut p, 0));
                }
                let (mut r, mut p) = boot();
                assert_eq!((p.bank, p.preset), (32, 2));
                for i in 0..99u8 {
                    p.recall(i / 3, i % 3);
                    r.refresh(&mut p);
                    let v = r.preset_report(&p);
                    assert_eq!(p.patch().output, i);
                    assert_eq!(v[1].to_le_bytes(), [i / 3, i % 3, i + 1, 99]);
                    assert_eq!(v[4], v[5]);
                    assert_eq!(v[6].to_le_bytes(), [1, 1, i, 0]);
                }
                let patches = [PRESETS[0]; 3];
                let record = p.bank_record(32, &patches);
                // A failed root write must not expose any of the three sectors.
                NOR.with_borrow_mut(|flash| flash.fail = true);
                assert!(!r.import(0, &record, 32, p.bank_data(32), &patches, 7));
                assert_eq!(boot().1.patch().output, 98);
                NOR.with_borrow_mut(|flash| flash.fail = false);
                for value in [15, 64, 33] {
                    let mut next = patches;
                    next[2].output = value;
                    assert!(r.import(0, &record, 32, p.bank_data(32), &next, 7));
                    let (fresh, loaded) = boot();
                    assert_eq!(loaded.bank_data(32), &next);
                    assert_eq!(loaded.bank_data(31)[2].output, 95);
                    assert_eq!(fresh.active, 98);
                    Board::with(|n| assert_eq!(n.global.cpu_mode, 1));
                    r = fresh;
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn background_saves_keep_sound_and_boot_selection_atomic() {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                let (mut r, mut p) = boot();
                let clean = p.patch();
                for b in [0xb0, 20, 0] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                assert_ne!(p.patch(), clean);
                Board::with(|n| n.global.cpu_mode = 1);
                r.globals_due = Some(800);
                r.background(&mut p, 799, true);
                assert_eq!(r.saves, [0; 3]);
                r.background(&mut p, 800, true);
                assert_eq!(r.saves, [0, 1, 0]);
                let (mut r, mut p) = boot();
                assert_eq!(p.patch(), clean);
                Board::with(|n| {
                    assert_eq!(n.global.cpu_mode, 1);
                    n.global.auto_save_preset = true;
                });
                for b in [0xb0, 20, 44] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                r.background(&mut p, u32::MAX - 500, true);
                for b in [0xb0, 20, 48] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                r.background(&mut p, u32::MAX - 100, true);
                r.background(&mut p, 498, true);
                assert_eq!(r.saves, [0; 3]);
                r.background(&mut p, 499, true);
                assert_eq!(r.saves, [1, 0, 0]);
                for b in [0xb0, 20, 55] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                r.background(&mut p, 514, true);
                let expected = p.patch();
                for b in [0xc0, 5] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                r.background(&mut p, 516, true);
                assert_eq!(r.saves, [2, 0, 0]);
                assert_eq!(p.bank_data(0)[0], expected);
                let (mut r, mut p) = boot();
                assert_eq!((p.bank, p.preset, p.patch()), (0, 0, expected));
                assert!(Board::with(|n| n.global.auto_save_preset));
                for b in [0xb0, 20, 10] {
                    p.midi(b);
                }
                r.refresh(&mut p);
                r.background(&mut p, 1000, true);
                NOR.with_borrow_mut(|flash| flash.fail = true);
                r.background(&mut p, 1600, true);
                assert!(p.write_error);
                assert_eq!(r.saves, [0, 0, 1]);
                assert_eq!(boot().1.patch(), expected);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn gp150_factory_sounds_keep_their_graph_and_audio_on_gp180() {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                let (mut rig, mut p) = boot();
                let mut reference = Box::new(FwNode::new());
                reference.seed_opening_preset = true;
                reference.init_defaults();
                // The original has one opening sound and copies of Clean.
                for pc in 0..99u8 {
                    let source = u16::from(pc) + 1;
                    reference.recall_working_sound(source);
                    p.midi(0xc0);
                    p.midi(pc);
                    rig.refresh(&mut p);
                    assert_eq!(rig.active, pc as usize);
                    assert!(rig.use_full_dsp[rig.active]);
                    let report = rig.preset_report(&p);
                    if pc < 2 {
                        std::println!(
                            "Factory P{:03} raw/scenes/D5 {:08x} {:08x} {:08x}",
                            source,
                            report[2],
                            report[3],
                            report[4]
                        );
                    }
                    assert_eq!(report[4], report[5]);
                    let mut wire = [0; PATCH_BYTES];
                    p.patch().write_midi(&mut wire);
                    assert_eq!(Patch::from_midi(&wire), Some(p.patch()));
                    Board::with(|n| {
                        assert_eq!(
                            &n.active_preset[0x2c..0x3c],
                            &reference.active_preset[0x2c..0x3c]
                        );
                        assert_eq!(&n.active_preset[12..14], &Board::PRESET_ID.to_le_bytes());
                        assert_eq!(n.dsp.tempo_bpm, reference.dsp.tempo_bpm);
                        assert_eq!(n.dsp.order, p.patch().order);
                        assert_eq!(
                            n.active_scenes,
                            PresetScenes::from_preset_bytes(&n.active_preset)
                        );
                        for scene in n.active_scenes.scenes {
                            assert_eq!(scene.bypass_mask, p.patch().enabled);
                        }
                        for (to, from) in n.dsp.order.into_iter().zip(reference.dsp.order) {
                            let (to, from) = (to as usize, from as usize);
                            let a = &n.dsp.slots[to];
                            let b = &reference.dsp.slots[from];
                            assert_eq!(a.enabled, b.enabled);
                            assert_eq!(a.effect_id, b.effect_id);
                            assert_eq!(a.params, b.params);
                            assert_eq!(n.dsp.routes[to], reference.dsp.routes[from]);
                        }
                        // Run identical stereo blocks so an accidental slot-dependent
                        // routing change cannot hide behind matching preset bytes.
                        let mut peak = 0.0f32;
                        for t in 0..32 {
                            let mut l: [f32; 64] = core::array::from_fn(|i| {
                                ((t * 64 + i) % 107) as f32 * 0.003 - 0.16
                            });
                            let mut r = l;
                            let (mut lhs, mut rhs) = (l, r);
                            reference.dsp.process_stereo_block(&mut lhs, &mut rhs);
                            n.dsp.process_stereo_block(&mut l, &mut r);
                            assert_eq!((l, r), (lhs, rhs));
                            peak = l.into_iter().fold(peak, |v, x| v.max(x.abs()));
                        }
                        assert!(peak > 0.001);
                    });
                }
                // A saved edit to the second amp is outside the three D5
                // parameters. It must win over seeding on the next boot.
                p.recall(0, 0);
                rig.refresh(&mut p);
                Board::with(|n| n.set_slot_param(4, 7, 42.0));
                assert!(rig.save(&mut p, 0));
                let (restored, _) = boot();
                assert_eq!(restored.active, 0);
                Board::with(|n| {
                    assert_eq!(n.dsp.slots[4].effect_id, 0xe40c_0001);
                    assert_eq!(n.dsp.slots[4].params[7], 42.0);
                });
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
