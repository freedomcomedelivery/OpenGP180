// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 bindings for the OpenGP150 LCD, FwNode, menu and gesture engines.
//! Shared menu semantics follow opengp150-wasm and the hardware panel.
//! Snapshot only display data under the node guard. Render after releasing it.
use crate as core150;
use crate::performance::player::{Player, SLOTS, SNAP};
use crate::{
    BLOCK_COUNT, CustomLcdLayout, DrumState, GlobalSettings, MAX_SLOT_PARAMS, TunerState,
    editor::{
        self, BlockEditor, ParaTurn, adjust_block_param, adjust_global_eq_item, adjust_global_item,
        build_selected_model_label, move_slot_in_order, quick_targets, step_selected_in_order,
    },
    effect_category_from_id, effect_param_descs,
    fs_ctrl::{FootswitchCtrl, FsAction, FsContext, MODE_TOAST_MS},
    fw_node::{ExpMenuDraft, FwNode},
    is_amp_mix_effect,
    lcd_ui::{
        self as lcd, DRUM_MENU_ITEMS, GLOBAL_CATEGORY_COUNT, GLOBAL_EQ_MENU_ITEMS, GP180_EXP_ROWS,
        HELP_GUIDE_PAGES, LcdNavState, LcdSink, LcdUiState, QuickKnobTarget, QuickKnobView, UiPage,
        UiRenderCache, global_category_items, global_subpage_item_idx,
    },
    looper::LooperStatus,
    midi::{PresetMidiConfig, StompTargetKind},
    panel::Events,
};

const DRUM: u32 = 1 << 10;
const BT: u32 = 1 << 11;
const SAVE: u32 = 1 << 13;
const MODE: u32 = 1 << 15;
const PARA: u32 = 1 << 16;
const C: u32 = 1 << 19;
/// Called before loading any saved E1 settings.
pub fn configure(node: &mut FwNode) {
    node.global.startup_view = core150::STARTUP_VIEW_RIG_VIEW;
    node.global.footswitch_mode = 0;
    node.midi_cfg = default_midi();
}

// The third physical switch shares SW A (stomp index 2), including its
// optional MIDI trigger. Persisted assignments replace these defaults on load.
pub const fn default_midi() -> PresetMidiConfig {
    let mut cfg = PresetMidiConfig::defaults();
    let mut i = 0;
    while i < 3 {
        let stomp = &mut cfg.stomps[i];
        stomp.enabled = true;
        stomp.targets[0].kind = if i == 2 {
            StompTargetKind::TapTempo
        } else {
            StompTargetKind::BlockBypass
        } as u8;
        stomp.targets[0].slot = [3, 7, 8][i];
        i += 1;
    }
    cfg
}

/// E4 inherited "Dual FS" (0) from the GP-150 for jack 1. On GP-180 that
/// jack has two positions only. Preserve an explicit TRS MIDI choice (2).
pub fn init_jacks(g: &mut GlobalSettings) {
    if g.ext_jack_mode != 2 {
        g.ext_jack_mode = 1;
    }
    g.exp_source = 1;
    g.exp1_toe_cal_raw = external_fs_mode(g) as u16;
}

/// GP-180 has no internal toe switch. Reuse its two configuration bytes
/// for the second socket, without changing the shared settings wire length.
pub fn external_fs_mode(g: &GlobalSettings) -> u8 {
    match g.exp1_toe_cal_raw {
        1 => 1,
        2 => 2,
        _ => 0,
    }
}

/// Round to the nearest percent and accept either TRS polarity.
pub fn exp2_percent(raw: u16, g: &GlobalSettings) -> u8 {
    let (heel, toe) = (g.exp2_cal_min, g.exp2_cal_max);
    if raw > 4095 || toe == heel {
        return 0;
    }
    let span = toe.abs_diff(heel) as u32;
    let pos = if toe > heel {
        raw.saturating_sub(heel)
    } else {
        heel.saturating_sub(raw)
    };
    ((pos as u32 * 100 + span / 2) / span).min(100) as u8
}

pub fn sync_globals(node: &mut FwNode, p: &Player) {
    node.global.usb_audio_vol = p.usb;
    node.global.bt_vol = p.bt_level;
    node.drum.enabled = p.drum;
    node.drum.style = p.style;
    node.drum.volume = p.drum_level;
    if node.drum.bpm != p.bpm as u16 {
        node.set_drum_bpm(p.bpm as u16);
    }
}

fn native(slot: usize, eid: u32) -> bool {
    slot == SNAP as usize
        && !core150::is_effect_empty(eid)
        && effect_category_from_id(eid, slot) == 3
        && core150::effect_model_from_id(eid, slot) == 0
}
fn percent(v: u8, d: i8) -> u8 {
    (v as i16 + d as i16).clamp(0, 100) as u8
}
fn wrap(v: u8, d: i8, n: usize) -> u8 {
    (v as i16 + d as i16).rem_euclid(n.max(1) as i16) as u8
}
fn screen_for(page: UiPage) -> u8 {
    match page {
        UiPage::BlockParams => core150::CUSTOM_LCD_SCREEN_FX_EDIT,
        UiPage::StompGig => core150::CUSTOM_LCD_SCREEN_STOMP,
        _ => core150::CUSTOM_LCD_SCREEN_HOME,
    }
}
fn active(end: u32, now: u32) -> bool {
    end != 0 && end.wrapping_sub(now) < 0x8000_0000
}

/// Requests leave the panel guard before recalling a preset or flushing a save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetlistAction {
    Jump(u8, u8),
    NextScene,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SetlistView {
    name: [u8; 16],
    index: u8,
    count: u8,
    song: core150::SongEntry,
    next_name: [u8; 16],
}

impl SetlistView {
    const EMPTY: Self = Self {
        name: [0; 16],
        index: 0,
        count: 0,
        song: core150::SongEntry::empty(),
        next_name: [0; 16],
    };

    fn capture(node: &FwNode) -> Self {
        let Some(list) = node.setlist_bank_ref().and_then(|bank| {
            bank.lists.get(node.global.active_setlist_idx as usize)
        }) else {
            return Self::EMPTY;
        };
        let count = list.song_count.min(core150::SETLIST_MAX_SONGS as u8);
        let index = node.global.active_song_idx.min(count.saturating_sub(1));
        let mut view = Self { name: list.name, count, index, ..Self::EMPTY };
        if let Some(next) = list.next_song(index) {
            view.song = list.songs[index as usize];
            view.next_name = next.name;
        }
        view
    }
}

/// Owned data only. No DSP bank references survive the IRQ handoff.
struct Frame {
    ids: [u32; BLOCK_COUNT],
    params: [[f32; MAX_SLOT_PARAMS]; BLOCK_COUNT],
    order: [u8; BLOCK_COUNT],
    routes: [u8; BLOCK_COUNT],
    label: [u8; 24],
    name: [u8; 16],
    slot: u16,
    sel: usize,
    enabled: u16,
    empty: u16,
    rate: u32,
    global: GlobalSettings,
    tuner: TunerState,
    drum: DrumState,
    midi: PresetMidiConfig,
    custom: CustomLcdLayout,
    stomp: u16,
    learning: bool,
    tempo: u16,
    scene: u8,
    looper: Option<LooperStatus>,
    dirty: bool,
    bypass: bool,
    native: bool,
    master: u8,
    snap: [u8; 3],
    bt: bool,
    battery_pct: u8,
    battery_charging: bool,
    exp_pct: u8,
    exp_raw: u16,
    exp2_pct: u8,
    exp2_raw: u16,
    exp1_b: bool,
    setlist: SetlistView,
    peak: u8,
    out: u8,
    gr: u16,
}
impl Frame {
    const fn new() -> Self {
        Self {
            ids: [0; BLOCK_COUNT],
            params: [[0.; MAX_SLOT_PARAMS]; BLOCK_COUNT],
            order: [0; BLOCK_COUNT],
            routes: [0; BLOCK_COUNT],
            label: [0; 24],
            name: [0; 16],
            slot: 0,
            sel: 0,
            enabled: 0,
            empty: 0,
            rate: 0,
            global: GlobalSettings::zeroed(),
            tuner: TunerState::zeroed(),
            drum: DrumState::zeroed(),
            midi: PresetMidiConfig::zeroed(),
            custom: CustomLcdLayout::zeroed(),
            stomp: 0,
            learning: false,
            tempo: 0,
            scene: 0,
            looper: None,
            dirty: false,
            bypass: false,
            native: false,
            master: 0,
            snap: [0; 3],
            bt: false,
            battery_pct: 255,
            battery_charging: false,
            exp_pct: 0,
            exp_raw: 0,
            exp2_pct: 0,
            exp2_raw: 0,
            exp1_b: false,
            setlist: SetlistView::EMPTY,
            peak: 0,
            out: 0,
            gr: 0,
        }
    }
}

/// Board reads are supplied by the main loop, after the audio guard is released.
#[derive(Default, Clone, Copy)]
pub struct Telemetry {
    pub usb_configured: bool,
    pub usb_loop_status: u8,
    pub usb_loop_diag: (u32, u32),
    pub cpu_pct: u8,
}

pub struct Ui {
    frame: Frame,
    cache: UiRenderCache,
    fs: FootswitchCtrl,
    nav: LcdNavState,
    exp_draft: ExpMenuDraft,
    page: UiPage,
    param_cursor: u8,
    param_scroll: u8,
    param_editing: bool,
    global_subpage: Option<u8>,
    global_cursor: u8,
    global_eq_cursor: u8,
    exp_cursor: u8,
    drum_cursor: u8,
    drum_pending: bool,
    exp_cal_step: u8,
    exp_anchor: u16,
    exp_until: u32,
    help_page: u8,
    tuner_page: u8,
    factory_reset_arm: bool,
    auto_trim_until_ms: u32,
    auto_trim_peak: f32,
    auto_trim_live_peak: f32,
    dirty_full: bool,
    now_ms: u32,
    mode: u8,
    toast: &'static [u8],
    toast_until: u32,
    save_prev_page: UiPage,
    save_name: [u8; 16],
    save_cursor: u8,
    saved_until: u32,
    knob: u8,
    knob_until: u32,
    para_pending: bool,
    pub(super) setlist_action: Option<SetlistAction>,
    pub(super) setlist_save: Option<(u32, [u8; 2])>,
    setlist_c_ms: Option<u32>,
    module_toggle: u32,
    selected: u8,
    suppress_footswitches: bool,
    stomp_c_pressed: bool,
    stomp_help_open: bool,
    initial: bool,
}

impl Ui {
    pub const fn new() -> Self {
        Self {
            frame: Frame::new(),
            cache: UiRenderCache::new(),
            fs: FootswitchCtrl::new(),
            nav: LcdNavState::new(0),
            exp_draft: ExpMenuDraft::new(),
            page: UiPage::Home,
            param_cursor: 0,
            param_scroll: 0,
            param_editing: false,
            global_subpage: None,
            global_cursor: 0,
            global_eq_cursor: 0,
            exp_cursor: 0,
            drum_cursor: 0,
            drum_pending: false,
            exp_cal_step: 0,
            exp_anchor: u16::MAX,
            exp_until: 0,
            help_page: 0,
            tuner_page: 0,
            factory_reset_arm: false,
            auto_trim_until_ms: 0,
            auto_trim_peak: 0.,
            auto_trim_live_peak: 0.,
            dirty_full: true,
            now_ms: 0,
            mode: 0,
            toast: b"",
            toast_until: 0,
            save_prev_page: UiPage::Home,
            save_name: [b' '; 16],
            save_cursor: 0,
            saved_until: 0,
            knob: 255,
            knob_until: 0,
            para_pending: false,
            setlist_action: None,
            setlist_save: None,
            setlist_c_ms: None,
            module_toggle: 0,
            selected: 4,
            suppress_footswitches: false,
            stomp_c_pressed: false,
            stomp_help_open: false,
            initial: true,
        }
    }
    pub(super) fn settings_page(&self) -> bool {
        matches!(
            self.page,
            UiPage::GlobalMenu
                | UiPage::GlobalEqMenu
                | UiPage::QuickKnobMenu
                | UiPage::ExpMenu
                | UiPage::AutoTrimWizard
        )
    }
    pub fn page_id(&self) -> u8 {
        self.page as u8
    }
    pub fn mode_index(&self) -> u8 {
        self.mode
    }
    fn notify(&mut self, text: &'static [u8]) {
        self.toast = text;
        self.toast_until = self.now_ms.wrapping_add(MODE_TOAST_MS);
    }
    fn reset_edit(&mut self) {
        self.param_cursor = 0;
        self.param_scroll = 0;
        self.param_editing = false;
        self.para_pending = false;
        self.module_toggle = 0;
        self.setlist_c_ms = None;
        self.exp_cal_step = 0;
        self.factory_reset_arm = false;
    }
    fn push(&mut self, page: UiPage) {
        if self.page == UiPage::SetlistDeck {
            self.nav.return_screen = UiPage::SetlistDeck;
        } else {
            self.nav.record_enter_overlay(self.page);
        }
        self.page = page;
        self.reset_edit();
        self.dirty_full = true;
    }
    pub fn home(&mut self) {
        self.reset_edit();
        self.page = UiPage::Home;
        self.nav = LcdNavState::new(0);
        self.global_subpage = None;
        self.dirty_full = true;
        self.stomp_help_open = false;
        self.fs = FootswitchCtrl::new();
        self.toast_until = 0;
        self.initial = false;
    }
    pub fn mode(&mut self, node: &mut FwNode, p: &mut Player, mode: u8, now: u32) {
        self.now_ms = now;
        self.initial = false;
        self.mode = mode.min(4);
        node.tuner.enabled = false;
        node.global.footswitch_mode = self.mode;
        p.stomp = self.mode == 1;
        self.page = editor::page_for_fs_mode(self.mode, node.global.startup_view);
        self.nav = LcdNavState::new_for_boot(node.global.startup_view, self.mode);
        self.fs = FootswitchCtrl::new();
        self.drum_pending = false;
        self.nav.sync_main_page(self.page);
        self.reset_edit();
        self.global_subpage = None;
        self.stomp_help_open = false;
        self.dirty_full = true;
        self.notify(FootswitchCtrl::mode_toast_label(self.mode));
    }
    // The displayed destination is a draft. Switching K2 must not change
    // the playing sound or make an unconfirmed name visible over MIDI.
    fn begin_save(&mut self, node: &mut FwNode, p: &mut Player) {
        node.tuner.enabled = false;
        self.save_prev_page = match self.page {
            UiPage::BlockParams
            | UiPage::EditChain
            | UiPage::StompGig
            | UiPage::CustomMain
            | UiPage::SetlistDeck => self.page,
            _ => self.nav.main_view,
        };
        self.save_name = editor::copy_preset_name_for_edit(&node.active_preset[0x2c..0x3c]);
        self.save_cursor = 0;
        self.saved_until = 0;
        self.toast_until = 0;
        self.para_pending = false;
        self.module_toggle = 0;
        self.param_editing = false;
        self.exp_cal_step = 0;
        self.drum_pending = false;
        self.page = UiPage::SavePrompt;
        self.dirty_full = true;
        self.suppress_footswitches = true;
        self.fs = FootswitchCtrl::new();
        p.target_bank = p.bank;
        p.slot = p.preset;
        p.save_open = true;
        p.write_error = false;
    }
    fn close_save(&mut self, p: &mut Player) {
        p.target_bank = p.bank;
        p.slot = p.preset;
        p.save_open = false;
        p.write_error = false;
        self.page = self.save_prev_page;
        self.param_editing = false;
        self.para_pending = false;
        self.toast_until = 0;
        self.dirty_full = true;
    }
    fn edit_save(&mut self, p: &mut Player, e: Events, knobs: [i8; 4]) {
        if e.rising & (1 << 14) != 0 || !p.save_open {
            self.close_save(p);
            return;
        }
        if e.rising & SAVE != 0 {
            p.commit = true;
            return;
        }
        if e.rising & BT != 0 {
            p.bluetooth = !p.bluetooth;
        }
        if knobs != [0; 4] || e.rising & PARA != 0 {
            self.toast_until = 0;
            p.write_error = false;
        }
        let [para, k1, k2, k3] = knobs;
        if e.rising & PARA != 0 {
            self.save_cursor = wrap(self.save_cursor, 1, 16);
        }
        self.save_cursor = wrap(self.save_cursor, k1, 16);
        let dest = wrap(3 * p.target_bank + p.slot, k2, SLOTS);
        p.target_bank = dest / 3;
        p.slot = dest % 3;
        let ch = &mut self.save_name[self.save_cursor as usize];
        for delta in [para, k3] {
            if delta != 0 {
                *ch = editor::step_save_char(*ch, delta);
            }
        }
    }
    pub(super) fn write_name(&self, name: &mut [u8]) {
        // Preserve the original padding of unchanged names on older NOR records.
        if editor::copy_preset_name_for_edit(name) != self.save_name {
            if self.save_name == [b' '; 16] {
                name.copy_from_slice(b"OpenGP180 Preset");
            } else {
                editor::commit_edited_preset_name(&self.save_name, name);
            }
        }
    }
    pub(super) fn saved(&mut self, p: &mut Player, ok: bool, now: u32) {
        self.now_ms = now;
        if ok {
            if self.page == UiPage::SavePrompt {
                self.close_save(p);
            }
            self.saved_until = now.wrapping_add(1200);
        } else {
            self.notify(b"SAVE FAILED");
        }
        self.dirty_full = true;
    }
    fn clamp(&mut self, node: &FwNode, was_model: bool) {
        let sel = self.selected as usize;
        let id = node.dsp.slots[sel].effect_id;
        if native(sel, id) {
            self.param_cursor = self.param_cursor.min(2);
            self.param_scroll = 0;
            return;
        }
        (self.param_cursor, self.param_scroll) = core150::clamp_menu_after_effect_change(
            id,
            sel,
            was_model,
            self.param_cursor,
            self.param_scroll,
            5,
        );
    }
    fn switch(&mut self, p: &mut Player, index: u8, toggle: bool) {
        let bank = index / 3;
        let preset = index % 3;
        if bank == p.bank {
            p.pick(preset, toggle)
        } else {
            p.recall(bank, preset)
        }
        self.selected = p.selected;
        self.reset_edit();
        self.dirty_full = true;
    }
    fn song(&mut self, node: &FwNode, list_delta: i8, step: i8) {
        let (li, si) = match self.setlist_action {
            Some(SetlistAction::Jump(li, si)) => (li, si),
            _ => (node.global.active_setlist_idx, node.global.active_song_idx),
        };
        let li = wrap(li, list_delta, core150::SETLIST_COUNT);
        let Some(bank) = node.setlist_bank_ref() else { return };
        let list = &bank.lists[li as usize];
        let si = list.step_song(if list_delta == 0 { si } else { 0 }, step as i32);
        self.setlist_action = Some(SetlistAction::Jump(li, si));
    }
    fn toggle(&mut self, node: &mut FwNode, p: &mut Player, sel: usize) {
        if core150::is_effect_empty(node.dsp.slots[sel].effect_id) {
            self.notify(b"EMPTY SLOT");
            return;
        }
        let on = !node.dsp.slots[sel].enabled;
        if node.try_set_slot_power(sel, on).is_err() {
            self.notify(b"BLOCK BUSY");
            return;
        }
        p.bypass = false;
        let mask = 1u16 << sel;
        if on {
            p.patch_mut().enabled |= mask
        } else {
            p.patch_mut().enabled &= !mask
        }
    }
    fn snap_edit(&mut self, p: &mut Player, index: usize, d: i8) {
        let fine = d.saturating_mul(2);
        match index {
            0 => {
                p.patch_mut().params[SNAP as usize] = percent(p.patch().params[SNAP as usize], fine)
            }
            1 => {
                let v = p.cursor.take().unwrap_or(p.patch().profile);
                p.patch_mut().profile = percent(v, d).min(99);
                p.profile_error = 0;
            }
            2 => p.patch_mut().output = percent(p.patch().output, fine),
            _ => return,
        }
        p.patch_mut().enabled |= 1 << SNAP;
        p.bypass = false;
        self.param_cursor = index as u8;
    }
    fn edit(&mut self, node: &mut FwNode, p: &mut Player, slot: usize, row: usize, d: i8) {
        let eid = node.dsp.slots[slot].effect_id;
        if native(slot, eid) {
            self.snap_edit(p, row, d);
            return;
        }
        // Only changing a model can move its descriptor. NAM and IR slots
        // also respond to PARA, but editing them should keep the current row.
        let model = effect_param_descs(eid, slot)
            .get(row)
            .is_some_and(|d| d.unit == core150::ParamUnit::ModelIndex);
        adjust_block_param(node, slot, row, d);
        if self.selected as usize == slot {
            self.clamp(node, model);
        }
    }
    fn quick(&mut self, node: &mut FwNode, p: &mut Player, k: usize, d: i8) {
        let layout = node.custom_lcd_screen(screen_for(self.page));
        let targets = if self.page == UiPage::BlockParams {
            layout.knob_targets
        } else {
            quick_targets(self.page, &node.global, layout)
        };
        let selected = self.selected as usize;
        if native(selected, node.dsp.slots[selected].effect_id)
            && (core150::QK_BLOCK_P1..=core150::QK_BLOCK_P3).contains(&targets[k])
        {
            self.snap_edit(p, (targets[k] - core150::QK_BLOCK_P1) as usize, d);
        } else {
            match editor::turn_quick_knob(node, targets[k], selected, d, 250) {
                QuickKnobTarget::InputDb | QuickKnobTarget::OutputVol | QuickKnobTarget::Bpm => {}
                QuickKnobTarget::SlotParam { slot, desc_idx } => {
                    self.edit(node, p, slot, desc_idx, d)
                }
                QuickKnobTarget::Absent => return,
            }
        }
        self.knob = k as u8;
        self.knob_until = self.now_ms.wrapping_add(600);
    }
    fn move_block(&mut self, node: &mut FwNode, p: &mut Player, d: i8) {
        move_slot_in_order(node, self.selected as usize, d);
        p.patch_mut().order = node.dsp.order;
    }
    fn chain(&mut self, node: &mut FwNode, p: &mut Player, k: usize, d: i8) {
        let sel = self.selected as usize;
        match k {
            0 => self.move_block(node, p, d),
            1 if editor::step_slot_effect(node, sel, d) => {
                if !core150::is_effect_empty(node.dsp.slots[sel].effect_id)
                    && !node.dsp.slots[sel].enabled
                {
                    self.toggle(node, p, sel);
                }
                self.reset_edit();
                self.dirty_full = true;
            }
            1 => self.notify(b"BLOCK BUSY"),
            _ => editor::step_slot_route(node, sel, d),
        }
    }
    fn global(&mut self, node: &mut FwNode, p: &mut Player, cur: usize, d: i8) {
        // Only advertise clock and charging modes supported by this board.
        if cur == 15 {
            node.global.usb_charge = wrap(node.global.usb_charge, d, 2);
            return;
        }
        if cur == 16 {
            node.global.cpu_mode = wrap(node.global.cpu_mode, d, 3);
            return;
        }
        if cur == 7 {
            p.bluetooth = !p.bluetooth;
            return;
        }
        if !adjust_global_item(node, cur, d) {
            return;
        }
        match cur {
            5 => p.usb = node.global.usb_audio_vol,
            8 => p.bt_level = node.global.bt_vol,
            18 => {
                self.mode = node.global.footswitch_mode;
                p.stomp = self.mode == 1;
                self.nav = LcdNavState::new_for_boot(node.global.startup_view, self.mode);
                self.nav.return_screen =
                    editor::page_for_fs_mode(self.mode, node.global.startup_view);
            }
            32 => {
                self.nav = LcdNavState::new_for_boot(node.global.startup_view, self.mode);
            }
            _ => {}
        }
    }
    fn global_click(&mut self, node: &mut FwNode, p: &mut Player) {
        let Some(cat) = self.global_subpage else {
            self.global_subpage = Some(self.global_cursor);
            self.global_cursor = 0;
            self.reset_edit();
            return;
        };
        let row = global_subpage_item_idx(cat, self.global_cursor);
        match row {
            12 => {
                self.global_eq_cursor = 0;
                self.push(UiPage::GlobalEqMenu)
            }
            13 => {
                self.exp_draft.begin(&node.global);
                self.exp_cursor = 0;
                self.push(UiPage::ExpMenu)
            }
            24 => self.push(UiPage::Looper),
            25 => {
                self.help_page = 0;
                self.push(UiPage::HelpGuide)
            }
            26 => self.notify(b"A+B+PARA PWR"),
            27 => {
                self.push(UiPage::AutoTrimWizard);
                self.restart_auto_trim(node);
            }
            28 if !self.factory_reset_arm => self.factory_reset_arm = true,
            28 => {
                node.global.home_quick_knobs = core150::DEFAULT_HOME_QUICK_KNOBS;
                node.global.fssd_quick_knobs = core150::DEFAULT_FSSD_QUICK_KNOBS;
                node.global.startup_view = core150::STARTUP_VIEW_RIG_VIEW;
                self.mode(node, p, 0, self.now_ms);
                self.notify(b"UI RESET");
            }
            33 => {
                self.global_eq_cursor = 0;
                self.push(UiPage::QuickKnobMenu)
            }
            2 | 3 | 7 | 11 | 14 | 15 | 16 | 18 | 19 | 20 | 21 | 22 | 23 | 29 | 31 | 32 | 34 => {
                self.global(node, p, row, 1)
            }
            _ => self.param_editing = !self.param_editing,
        }
    }
    fn restart_auto_trim(&mut self, node: &mut FwNode) {
        self.auto_trim_until_ms = self.now_ms.wrapping_add(5000);
        self.auto_trim_peak = 0.;
        self.auto_trim_live_peak = 0.;
        node.dsp.raw_adc_peak_hold_ui = 0.;
    }
    fn update_auto_trim(&mut self, node: &mut FwNode) {
        // Retain transient peaks between LCD redraws without touching the host meter.
        let held = core::mem::take(&mut node.dsp.raw_adc_peak_hold_ui);
        let peak = core150::dsp::sanitize_meter_peak(held.max(node.dsp.raw_adc_peak));
        self.auto_trim_live_peak = peak.max(self.auto_trim_live_peak * 0.90);
        if self.auto_trim_until_ms != 0 {
            self.auto_trim_peak = self.auto_trim_peak.max(peak);
            if self.now_ms.wrapping_sub(self.auto_trim_until_ms) < 0x8000_0000 {
                self.auto_trim_until_ms = 0;
            }
        }
    }
    fn drum_step(node: &mut FwNode, row: u8, delta: i8) {
        editor::turn_drum(node, row, delta);
        if row == 0 && node.drum.enabled && node.drum.sync {
            node.dsp.tempo_bpm = node.drum.bpm.clamp(40, 250);
        }
    }
    fn expression(&mut self, node: &mut FwNode) {
        let raw = node.exp2_raw;
        let staging = self.page == UiPage::ExpMenu
            && (self.param_editing || self.exp_draft.dirty || self.exp_cal_step != 0);
        if node.global.ext_jack_mode != 1 || raw > 4095 {
            self.exp_anchor = u16::MAX;
            return;
        }
        // The first sample establishes a baseline. Never jump to the
        // unplugged input level at boot, on a mux change or after BACK.
        if self.exp_anchor == u16::MAX || staging {
            self.exp_anchor = raw;
            return;
        }
        let pct = exp2_percent(raw, &node.global);
        let old = exp2_percent(self.exp_anchor, &node.global);
        let deadband = if self.page == UiPage::ExpMenu { 6 } else { 24 };
        if pct != old && (raw.abs_diff(self.exp_anchor) > deadband || matches!(pct, 0 | 100)) {
            self.exp_anchor = raw;
            self.exp_until = self.now_ms.wrapping_add(1200);
            node.apply_exp_pedal(2, pct);
        }
    }
    fn exp_step(&mut self, row: usize, d: i8) -> bool {
        let Some(&item) = GP180_EXP_ROWS.get(row) else {
            return false;
        };
        let g = &mut self.exp_draft.draft;
        match item {
            1 => g.ext_jack_mode = 1 + (g.ext_jack_mode as i32 - 1 + d as i32).rem_euclid(2) as u8,
            16 => {
                g.exp1_toe_cal_raw = (external_fs_mode(g) as i32 + d as i32).rem_euclid(3) as u16;
            }
            _ => return self.exp_draft.step_item(item, d),
        }
        self.exp_draft.dirty = true;
        true
    }
    fn exp_click(&mut self, node: &mut FwNode) {
        let raw = node.exp2_raw;
        if self.exp_cal_step != 0 || GP180_EXP_ROWS[self.exp_cursor as usize] == 10 {
            if node.global.ext_jack_mode != 1 || raw > 4095 {
                self.notify(b"SET JACK 1 TO EXP");
                return;
            }
            match self.exp_cal_step {
                0 => {
                    self.exp_cal_step = 1;
                    return;
                }
                1 => {
                    // Stage both endpoints so BACK cannot leave half a calibration.
                    self.exp_draft.draft.exp2_cal_min = raw;
                    self.exp_cal_step = 2;
                    return;
                }
                _ if raw.abs_diff(self.exp_draft.draft.exp2_cal_min) < 16 => {
                    self.notify(b"MOVE PEDAL TO TOE");
                    return;
                }
                _ => {
                    self.exp_draft.draft.exp2_cal_max = raw;
                    self.exp_draft.dirty = true;
                    self.exp_cal_step = 0;
                    self.notify(b"EXP CALIBRATED");
                }
            }
        }
        if self.param_editing || self.exp_draft.dirty {
            self.param_editing = false;
            let pct = exp2_percent(raw, &self.exp_draft.draft);
            self.exp_draft.commit_into(node, 0, pct);
            self.exp_anchor = raw;
        } else {
            self.param_editing = true;
        }
    }
    // GP-150 EDIT is a long PARA press here. Short PARA, BACK and GLOBAL
    // retain their Suite wire indices. Remapping only applies to Custom Home.
    fn custom_button(&mut self, node: &mut FwNode, p: &mut Player, key: usize) {
        use core150::CustomBtnAction as Action;
        let layout = node.custom_lcd_screen(0);
        let action = match Action::from_u8(layout.btn_map[key]) {
            Action::Auto => match key {
                0 => Action::FxGrid2x6,
                1 => Action::QuickKnobEdit,
                2 => return,
                _ => Action::GlobalSettings,
            },
            action => action,
        };
        self.toast_until = 0;
        self.dirty_full = true;
        match action {
            Action::Auto => {}
            Action::FxGrid2x6 | Action::OriginalView => {
                self.page = self.nav.enter_home_from(UiPage::CustomMain);
                self.reset_edit();
            }
            Action::QuickKnobEdit => self.push(UiPage::BlockParams),
            Action::StompDeckFssd => self.mode(node, p, 1, self.now_ms),
            Action::Tuner => {
                self.nav.record_enter_tuner(self.page);
                node.tuner.mode = 2;
                node.tuner.enabled = true;
                self.tuner_page = 0;
            }
            Action::Looper => self.push(UiPage::Looper),
            Action::GlobalSettings => {
                self.push(UiPage::GlobalMenu);
                self.global_subpage = None;
                self.global_cursor = 0;
            }
            Action::CustomPageNext | Action::CustomPagePrev => {
                // Widget page 0 is pinned, pages 1..7 use the renderer's
                // zero-based groups of three parameter positions.
                let pages = layout.widgets.iter().take(layout.widget_count as usize)
                    .filter(|w| w.is_visible()).map(|w| w.page()).max().unwrap_or(0).max(1);
                let step = if action == Action::CustomPageNext { 1 } else { -1 };
                self.param_cursor = 3 * wrap(self.param_cursor / 3, step, pages as usize);
            }
        }
    }
    fn para_click(&mut self, node: &mut FwNode, p: &mut Player) {
        if node.tuner.enabled {
            self.tuner_page ^= 1;
            return;
        }
        let sel = self.selected as usize;
        match self.page {
            UiPage::Home => self.push(UiPage::BlockParams),
            UiPage::CustomMain => self.custom_button(node, p, 1),
            UiPage::StompGig => {
                if self.stomp_help_open {
                    self.stomp_help_open = false;
                } else {
                    self.page = self.nav.enter_home_from(self.page);
                }
            }
            UiPage::EditChain => self.toggle(node, p, sel),
            UiPage::BlockParams => {
                let editor = BlockEditor::read(node, sel);
                let id = editor.effect_id();
                if core150::is_effect_empty(id) {
                    self.push(UiPage::EditChain);
                } else if native(sel, id) {
                    self.toggle(node, p, sel)
                } else if editor.rotary() {
                    self.param_cursor = editor.step_page(self.param_cursor, 1);
                    self.param_scroll = 0;
                    self.param_editing = false;
                } else {
                    self.param_editing = !self.param_editing
                }
            }
            UiPage::GlobalMenu => self.global_click(node, p),
            UiPage::QuickKnobMenu => {
                match editor::reset_quick_knob(node, self.global_eq_cursor as usize) {
                    Some(editor::KnobStorage::Custom) => node.pending_lcd_layout_save = true,
                    None => self.param_editing = !self.param_editing,
                    _ => {}
                }
            }
            UiPage::ExpMenu => self.exp_click(node),
            UiPage::Looper => node.looper_action(2),
            UiPage::HelpGuide => {
                self.help_page = wrap(self.help_page, 1, HELP_GUIDE_PAGES as usize)
            }
            UiPage::AutoTrimWizard => {
                if self.auto_trim_peak >= 0.001 {
                    node.global.input_level_db = core150::recommend_gain_calibration_db(
                        self.auto_trim_peak,
                        node.global.input_level_db,
                    );
                    self.auto_trim_until_ms = 0;
                    self.page = UiPage::Home;
                    self.notify(FootswitchCtrl::mode_toast_label(10));
                } else {
                    self.restart_auto_trim(node);
                    self.notify(FootswitchCtrl::mode_toast_label(11));
                }
                self.toast_until = self.now_ms.wrapping_add(1200);
            }
            UiPage::SetlistDeck => self.page = self.nav.enter_home_from(UiPage::SetlistDeck),
            UiPage::GlobalEqMenu if matches!(self.global_eq_cursor, 0 | 1 | 4 | 14) => {
                adjust_global_eq_item(node, self.global_eq_cursor as usize, 1);
            }
            UiPage::DrumMenu if matches!(self.drum_cursor, 0 | 5) => {
                Self::drum_step(node, self.drum_cursor, 1);
            }
            UiPage::GlobalEqMenu | UiPage::DrumMenu => self.param_editing = !self.param_editing,
            UiPage::SavePrompt => {}
        }
    }

    fn back(&mut self, node: &mut FwNode, p: &mut Player) {
        self.toast_until = 0;
        if p.cursor.take().is_some() {
            p.profile_error = 0;
            return;
        }
        if node.tuner.enabled {
            node.tuner.enabled = false;
            self.page = self.nav.pop_tuner_return();
            return;
        }
        if self.factory_reset_arm {
            self.factory_reset_arm = false;
            return;
        }
        if self.exp_cal_step != 0 {
            self.exp_cal_step = 0;
            self.exp_draft.begin(&node.global);
            return;
        }
        if self.param_editing {
            self.param_editing = false;
            self.exp_draft.cancel(&node.global);
            return;
        }
        match self.page {
            UiPage::Home => {
                if self.mode == 4 {
                    self.page = UiPage::SetlistDeck;
                } else if let Some(page) = self.nav.back_from_home(node.global.footswitch_mode) {
                    self.page = page;
                }
            }
            UiPage::GlobalMenu if self.global_subpage.is_some() => {
                self.global_cursor = self.global_subpage.take().unwrap_or(0)
            }
            UiPage::AutoTrimWizard => {
                self.auto_trim_until_ms = 0;
                self.global_subpage = Some(1);
                self.page = UiPage::GlobalMenu;
            }
            UiPage::ExpMenu | UiPage::HelpGuide | UiPage::QuickKnobMenu | UiPage::GlobalEqMenu => {
                self.page = UiPage::GlobalMenu;
            }
            UiPage::StompGig => self.stomp_help_open = false,
            UiPage::CustomMain => {}
            _ => self.page = self.nav.pop_return_screen(),
        }
        self.reset_edit();
    }
    fn turn(&mut self, node: &mut FwNode, p: &mut Player, k: usize, d: i8) {
        let para = k == 0;
        let key = k.saturating_sub(1);
        if node.tuner.enabled {
            if para {
                self.tuner_page ^= 1;
            } else {
                editor::turn_tuner(node, self.tuner_page, key, d);
            }
            return;
        }
        match self.page {
            UiPage::Home | UiPage::CustomMain | UiPage::EditChain if para => {
                self.selected = step_selected_in_order(&node.dsp.order, self.selected, d);
                self.reset_edit();
            }
            UiPage::StompGig if para => {
                self.switch(p, wrap(p.bank * 3 + p.preset, d, SLOTS), false)
            }
            UiPage::Home | UiPage::CustomMain | UiPage::StompGig => self.quick(node, p, key, d),
            UiPage::BlockParams => {
                let sel = self.selected as usize;
                let editor = BlockEditor::read(node, sel);
                let id = editor.effect_id();
                if native(sel, id) {
                    self.snap_edit(p, if para { 1 } else { key }, d);
                } else if !para && node.global.startup_view == core150::STARTUP_VIEW_CUSTOM
                    && node.custom_lcd_screen(screen_for(self.page)).screen_enabled()
                {
                    self.quick(node, p, key, d);
                } else if !para {
                    let row =
                        editor.first_knob_row(self.param_cursor, self.param_scroll, true) + key;
                    if row < effect_param_descs(id, sel).len() {
                        self.param_cursor = row as u8;
                        self.edit(node, p, sel, row, d);
                    }
                } else {
                    match editor.turn(self.param_cursor, self.param_editing, d) {
                        ParaTurn::Cursor(cursor) => {
                            self.param_cursor = cursor;
                            self.clamp(node, false);
                        }
                        ParaTurn::Page(cursor) => self.param_cursor = cursor,
                        ParaTurn::Edit {
                            row,
                            step,
                            keep_page,
                        } => {
                            let cursor = self.param_cursor;
                            self.edit(node, p, sel, row, step);
                            if keep_page {
                                self.param_cursor =
                                    editor.retained_page(cursor, node.dsp.slots[sel].effect_id);
                                self.param_scroll = 0;
                            }
                        }
                    }
                }
            }
            UiPage::EditChain => self.chain(node, p, key, d),
            UiPage::GlobalMenu => {
                self.factory_reset_arm = false;
                if let Some(cat) = self.global_subpage {
                    if !para || self.param_editing {
                        let idx = if para {
                            self.global_cursor as usize
                        } else {
                            lcd::global_subpage_item_scroll(cat, self.global_cursor as usize) + key
                        };
                        if let Some(row) = global_category_items(cat).get(idx) {
                            self.global_cursor = idx as u8;
                            self.global(node, p, *row as usize, d);
                        }
                    } else {
                        self.global_cursor =
                            wrap(self.global_cursor, d, global_category_items(cat).len());
                    }
                } else {
                    self.global_cursor = wrap(self.global_cursor, d, GLOBAL_CATEGORY_COUNT);
                }
            }
            UiPage::GlobalEqMenu | UiPage::QuickKnobMenu => {
                let eq = self.page == UiPage::GlobalEqMenu;
                let count = if eq {
                    GLOBAL_EQ_MENU_ITEMS
                } else {
                    lcd::QUICK_KNOB_MENU_ITEMS
                };
                if para && !self.param_editing {
                    self.global_eq_cursor = wrap(self.global_eq_cursor, d, count);
                    return;
                }
                let row = if para {
                    self.global_eq_cursor as usize
                } else {
                    let offset =
                        (self.global_eq_cursor as usize).saturating_sub(if eq { 3 } else { 4 });
                    offset + key
                };
                if eq {
                    adjust_global_eq_item(node, row, d);
                } else {
                    if editor::step_quick_knob(node, row, d) == Some(editor::KnobStorage::Custom) {
                        node.pending_lcd_layout_save = true;
                    }
                }
            }
            UiPage::ExpMenu if self.exp_cal_step == 0 => {
                if para && !self.param_editing {
                    self.exp_cursor = wrap(self.exp_cursor, d, GP180_EXP_ROWS.len());
                } else {
                    let row = if para {
                        self.exp_cursor as usize
                    } else {
                        (self.exp_cursor as usize).saturating_sub(4) + key
                    };
                    if self.exp_step(row, d) {
                        self.param_editing = true;
                        self.exp_cursor = row as u8;
                    }
                }
            }
            UiPage::DrumMenu => {
                if para && !self.param_editing {
                    self.drum_cursor = wrap(self.drum_cursor, d.signum(), DRUM_MENU_ITEMS);
                    return;
                }
                let row = if para {
                    self.drum_cursor
                } else {
                    editor::DRUM_KNOB_ROWS[key]
                };
                let delta = if matches!(row, 1 | 3) { d.signum() } else { d };
                Self::drum_step(node, row, delta);
            }
            UiPage::AutoTrimWizard => {
                if para {
                    self.restart_auto_trim(node);
                } else if k == 3 {
                    adjust_global_item(node, 0, d);
                }
            }
            UiPage::SetlistDeck => {
                if k == 1 {
                    self.song(node, d, 0);
                } else if para {
                    self.song(node, 0, d)
                }
            }
            UiPage::HelpGuide => {
                self.help_page = wrap(self.help_page, d, HELP_GUIDE_PAGES as usize)
            }
            UiPage::Looper => editor::turn_looper(node, key, d),
            _ => {}
        }
    }
    pub(super) fn midi_ms(&self) -> u32 { self.now_ms }

    // FwNode owns the assignments. Mirror the values also represented by the
    // three-switch board so the next panel scan cannot undo a MIDI change.
    pub(super) fn after_midi(
        &mut self,
        node: &mut FwNode,
        p: &mut Player,
        out: &core150::fw_node::MidiProcessOutcome,
    ) {
        if out.switched_preset {
            let slot = core150::normalize_preset_slot(node.active_slot) - 1;
            self.switch(p, slot as u8, false);
        }
        if out.dirty_global && self.mode != node.global.footswitch_mode {
            self.mode(node, p, node.global.footswitch_mode, self.now_ms);
        }
        p.bt_level = node.global.bt_vol;
        p.usb = node.global.usb_audio_vol;
        p.drum = node.drum.enabled;
        p.style = node.drum.style;
        p.bpm = node.drum.bpm.clamp(40, 250) as u8;
        p.drum_level = node.drum.volume;
        if out.feedback_len != 0 {
            p.queue_feedback(out.feedback, out.feedback_len);
        }
        // The shared MIDI engine caches bank-format slot numbers. The
        // GP-180 graph is standalone until exported by the Suite codec.
        if node.active_preset[..2] == [0, 0] {
            node.active_preset[4..6].fill(0);
        }
    }

    fn foot(&mut self, node: &mut FwNode, p: &mut Player, e: Events) {
        if self.suppress_footswitches {
            self.suppress_footswitches = e.down & (7 << 17) != 0;
            return;
        }
        let ctx = match self.page {
            UiPage::StompGig => FsContext::StompDeck,
            UiPage::DrumMenu => FsContext::Drum,
            UiPage::Looper => FsContext::Looper,
            _ => FsContext::Normal,
        };
        let mom = |idx: usize| {
            let s = node.midi_cfg.stomps[idx];
            s.enabled && s.behavior == 1
        };
        let moments = mom(0) as u8 | ((mom(1) as u8) << 1);
        let mut action = self.fs.update_with_hold_mode(
            ((e.down >> 17) & 3) as u8,
            self.now_ms,
            ctx,
            node.tuner.enabled,
            node.global.footswitch_mode,
            moments,
            node.global.fs_ab_hold_mode,
        );
        if e.rising & C != 0 {
            action = if node.tuner.enabled {
                FsAction::TunerExit
            } else if self.page == UiPage::Looper {
                FsAction::LooperAction(2)
            } else if self.mode == 1 || self.mode == 3 {
                self.stomp_c_pressed = mom(2);
                FsAction::StompPress(2)
            } else if self.mode == 2 {
                FsAction::StepScene(1)
            } else if self.mode == 4 {
                self.setlist_c_ms = Some(self.now_ms);
                FsAction::None
            } else {
                self.switch(p, p.bank * 3 + 2, true);
                FsAction::None
            };
        } else if e.hold & C != 0 && self.setlist_c_ms.take().is_some() {
            self.setlist_action = Some(SetlistAction::NextScene);
        } else if e.falling & C != 0 && self.setlist_c_ms.is_some() {
            // Use the original press time even though the gesture resolves on release.
            if let Some(ms) = self.setlist_c_ms.take() {
                node.apply_tap_tempo(8, ms);
            }
        } else if e.falling & C != 0 && self.stomp_c_pressed {
            self.stomp_c_pressed = false;
            action = FsAction::StompRelease(2)
        }
        match action {
            FsAction::None | FsAction::TapTempoTimeout => {}
            FsAction::TunerToggle => {
                self.nav.record_enter_tuner(self.page);
                self.tuner_page = 0;
                node.tuner.mode = 2;
                node.tuner.enabled = true;
                self.toast_until = 0;
                self.dirty_full = true;
            }
            FsAction::TunerExit => {
                node.tuner.enabled = false;
                self.page = self.nav.pop_tuner_return();
                self.dirty_full = true;
            }
            FsAction::TunerMuteBypassToggle => {
                node.tuner.mode = if node.tuner.mode == 2 { 0 } else { 2 }
            }
            FsAction::CycleQuickMode(next) => {
                let next = match self.mode {
                    2 if node.global.setlist_in_cycle => 4,
                    4 => 0,
                    _ => next,
                };
                self.mode(node, p, next, self.now_ms)
            }
            FsAction::CycleAllMode => {
                let (mode, looper) =
                    FootswitchCtrl::next_cycle_all_mode(self.mode, self.page == UiPage::Looper);
                self.mode(node, p, mode, self.now_ms);
                if looper {
                    self.push(UiPage::Looper);
                    self.notify(b"MODE: LOOPER");
                }
            }
            FsAction::TapTempoHit => node.apply_tap_tempo(8, self.now_ms),
            FsAction::ToggleLooperPage => {
                if self.page == UiPage::Looper {
                    self.page = self.nav.pop_return_screen()
                } else {
                    self.push(UiPage::Looper)
                }
            }
            FsAction::LooperAction(op) => node.looper_action(op),
            FsAction::DrumToggle => Self::drum_step(node, 0, 1),
            FsAction::DrumTap => node.apply_drum_tap_tempo(self.now_ms),
            FsAction::StepPreset(step) if self.mode == 4 => self.song(node, 0, step),
            FsAction::StepPreset(step) if self.mode == 3 => {
                self.switch(p, wrap(p.bank * 3 + p.preset, step, SLOTS), false)
            }
            FsAction::StepPreset(step) => self.switch(p, p.bank * 3 + u8::from(step > 0), true),
            FsAction::StepScene(d) => {
                let scene = (node.active_scenes.active_scene + d) % 4;
                node.pending_scene_asset_sync |= node.select_scene_rt(scene);
            }
            FsAction::StompPress(i) | FsAction::StompRelease(i) => {
                let pressed = matches!(action, FsAction::StompPress(_));
                let outcome = node.trigger_stomp_slot(i, pressed, None, self.now_ms);
                if outcome.handled {
                    self.after_midi(node, p, &outcome);
                }
            }
        }
    }
    pub fn input(
        &mut self,
        node: &mut FwNode,
        p: &mut Player,
        e: Events,
        knobs: [i8; 4],
        now: u32,
    ) {
        self.now_ms = now;
        sync_globals(node, p);
        p.stomp_leds = if p.stomp {
            let mask = node.stomp_active_mask();
            Some(core::array::from_fn(|i| {
                if mask & (1 << i) == 0 {
                    return 0;
                }
                match node.midi_cfg.stomps[i].led_color {
                    0 => [1, 2, 3][i],
                    color => color.min(core150::FS_LED_MAX),
                }
            }))
        } else { None };
        // Rig compares preset bytes around actual panel events for autosave.
        // Defer a coincident movement to the next idle scan.
        if e.rising | e.falling | e.hold == 0 && knobs == [0; 4] {
            self.expression(node);
        }
        if self.page == UiPage::AutoTrimWizard {
            self.update_auto_trim(node);
        }
        if self.initial {
            self.initial = false;
            self.mode = node.global.footswitch_mode.min(4);
            self.nav = LcdNavState::new_for_boot(node.global.startup_view, self.mode);
            self.page = if self.mode == 4 {
                UiPage::SetlistDeck
            } else {
                self.nav.main_view
            };
        }
        if node.pending_lcd_view_activate && !p.save_open {
            node.pending_lcd_view_activate = false;
            self.nav = LcdNavState::new_for_boot(node.global.startup_view, self.mode);
            self.page = self.nav.main_view;
            self.global_subpage = None;
            self.stomp_help_open = false;
            self.toast_until = 0;
            self.reset_edit();
            self.dirty_full = true;
        }
        if self.selected != p.selected {
            self.selected = p.selected.min(11);
            self.reset_edit();
            self.dirty_full = true;
        }
        for (tick, delta) in p.ticks.iter_mut().zip(knobs) {
            *tick = tick.wrapping_add(delta as i32);
        }
        if p.write_error && self.page != UiPage::SavePrompt {
            self.notify(b"SAVE FAILED");
            p.write_error = false;
        }
        if !p.save_open
            && !matches!(self.page, UiPage::ExpMenu | UiPage::AutoTrimWizard)
            && e.rising & (3 << 24) != 0
        {
            let idx = usize::from(e.rising & (1 << 24) == 0);
            if node.ctrl_map.ctrl[idx] != core150::PresetControlMap::default().ctrl[idx] {
                let previous = node.active_slot;
                node.trigger_ctrl_footswitch(idx);
                self.after_midi(node, p, &core150::fw_node::MidiProcessOutcome {
                    switched_preset: node.active_slot != previous,
                    ..Default::default()
                });
            } else {
                // With no custom assignment retain the GP-180 bank controls.
                let backward = external_fs_mode(&node.global) == 2 && idx == 0;
                let next = wrap(p.bank * 3 + p.preset, if backward { -1 } else { 1 }, SLOTS);
                self.switch(p, next, false);
            }
        }
        if e.rising & MODE != 0 {
            if self.page == UiPage::SavePrompt {
                self.close_save(p);
            }
            self.mode(node, p, (self.mode + 1) % 5, now);
            return;
        }
        if self.page == UiPage::SavePrompt {
            self.edit_save(p, e, knobs);
            return;
        }
        if e.rising & SAVE != 0 {
            if self.page == UiPage::ExpMenu && (self.exp_cal_step != 0 || self.exp_draft.dirty) {
                self.exp_click(node);
                return;
            }
            self.begin_save(node, p);
            return;
        }
        self.foot(node, p, e);
        let rising = e.rising & 0xffff;
        if rising.count_ones() == 1 {
            self.toast_until = 0;
            match rising.trailing_zeros() {
                i @ 0..=9 => {
                    node.tuner.enabled = false;
                    let again = self.selected == i as u8;
                    self.selected = i as u8;
                    if again && self.page == UiPage::BlockParams {
                        self.module_toggle = 1 << i;
                    } else if again && self.page == UiPage::Home || self.page == UiPage::BlockParams
                    {
                        self.push(UiPage::BlockParams);
                    } else {
                        self.page = UiPage::Home;
                        self.reset_edit();
                    }
                }
                10 => self.drum_pending = true,
                11 => p.bluetooth = !p.bluetooth,
                key @ (12 | 14) if self.page == UiPage::CustomMain && !node.tuner.enabled => {
                    self.custom_button(node, p, if key == 12 { 3 } else { 2 });
                }
                12 => {
                    node.tuner.enabled = false;
                    if matches!(
                        self.page,
                        UiPage::GlobalMenu
                            | UiPage::GlobalEqMenu
                            | UiPage::QuickKnobMenu
                            | UiPage::ExpMenu
                            | UiPage::AutoTrimWizard
                            | UiPage::HelpGuide
                    ) {
                        self.auto_trim_until_ms = 0;
                        self.page = self.nav.pop_return_screen();
                        self.reset_edit();
                    } else {
                        self.push(UiPage::GlobalMenu);
                        self.global_cursor = 0;
                    }
                    self.global_subpage = None;
                    self.stomp_help_open = false;
                    self.dirty_full = true;
                }
                14 => self.back(node, p),
                _ => {}
            }
        }
        // A hold opens/closes the drum editor without toggling the beat.
        if self.drum_pending && e.hold & DRUM != 0 {
            self.drum_pending = false;
            self.stomp_help_open = false;
            node.tuner.enabled = false;
            if self.page == UiPage::DrumMenu {
                self.page = self.nav.pop_return_screen();
                self.reset_edit();
                self.dirty_full = true;
            } else {
                self.push(UiPage::DrumMenu);
            }
        }
        if self.drum_pending && e.falling & DRUM != 0 {
            self.drum_pending = false;
            Self::drum_step(node, 0, 1);
        }
        // A held effect key jumps straight to the model selector. A
        // short repeat toggles only on release, so browsing never mutes it.
        let held = e.hold & 0x3ff;
        if held.count_ones() == 1 {
            let slot = held.trailing_zeros() as usize;
            self.selected = slot as u8;
            self.push(UiPage::BlockParams);
            let eid = node.dsp.slots[slot].effect_id;
            if let Some(row) = core150::block_para_model_desc_index(eid, slot) {
                self.param_cursor = row as u8;
                self.clamp(node, false);
                self.param_editing =
                    !core150::is_rotary_block_edit(node.global.startup_view, eid, slot);
            }
        }
        if self.module_toggle & e.falling != 0 {
            let slot = self.module_toggle.trailing_zeros() as usize;
            self.module_toggle = 0;
            self.toggle(node, p, slot);
        }
        if e.rising & PARA != 0 {
            self.toast_until = 0;
            self.para_pending = true
        }
        if e.hold & PARA != 0 && self.para_pending {
            self.para_pending = false;
            if !node.tuner.enabled {
                match self.page {
                    UiPage::CustomMain => self.custom_button(node, p, 0),
                    UiPage::Home => self.push(UiPage::EditChain),
                    UiPage::EditChain => self.push(UiPage::BlockParams),
                    UiPage::SetlistDeck => self.song(node, 0, 0),
                    UiPage::BlockParams => self.toggle(node, p, self.selected as usize),
                    UiPage::StompGig => {
                        self.stomp_help_open = !self.stomp_help_open;
                        self.dirty_full = true;
                    }
                    _ => {}
                }
            }
        }
        if e.falling & PARA != 0 && self.para_pending {
            self.para_pending = false;
            self.para_click(node, p);
        }
        for (k, d) in knobs.into_iter().enumerate() {
            if d != 0 {
                self.toast_until = 0;
                if k == 0
                    && e.down & PARA != 0
                    && !node.tuner.enabled
                    && matches!(self.page, UiPage::Home | UiPage::EditChain)
                {
                    self.para_pending = false;
                    self.push(UiPage::EditChain);
                    self.move_block(node, p, d);
                } else {
                    self.turn(node, p, k, d);
                }
            }
        }
        p.selected = self.selected;
        p.drum = node.drum.enabled;
        p.style = node.drum.style;
        p.bpm = node.drum.bpm.clamp(40, 250) as u8;
        p.drum_level = node.drum.volume;
    }

    /// Capture the state at one point in the audio/control cycle. Large
    /// tables (e.g. the preset bank) stay in the engine.
    #[inline(never)]
    pub fn snapshot(&mut self, node: &FwNode, p: &Player, now: u32, peak: u8, dirty: bool) {
        self.now_ms = now;
        let f = &mut self.frame;
        for (i, slot) in node.dsp.slots.iter().enumerate() {
            f.ids[i] = slot.effect_id;
            f.params[i] = slot.params;
        }
        f.sel = p.selected.min(11) as usize;
        f.native = native(f.sel, f.ids[f.sel]);
        f.master = p.volume;
        let patch = p.patch();
        f.snap = [
            patch.params[SNAP as usize],
            p.cursor.unwrap_or(patch.profile) + 1,
            patch.output,
        ];
        f.label = if f.native {
            let mut label = [0; 24];
            if p.profile_error == 0 {
                if p.profile_name.iter().all(|b| *b == 0 || *b == b' ') {
                    label[..8].copy_from_slice(b"SnapTone");
                } else {
                    label[..12].copy_from_slice(&p.profile_name);
                }
            } else {
                label[..11].copy_from_slice(b"NO PROFILE ");
            }
            label
        } else {
            build_selected_model_label(node, f.sel)
        };
        f.order = node.dsp.order;
        f.routes = node.dsp.routes;
        let name = &node.active_preset[0x2c..0x3c];
        if self.page == UiPage::SetlistDeck {
            let view = SetlistView::capture(node);
            self.dirty_full |= f.setlist != view
                || f.slot != u16::from(3 * p.bank + p.preset + 1)
                || f.scene != node.active_scenes.active_scene
                || f.tempo != node.dsp.tempo_bpm;
            f.setlist = view;
        }
        f.name.copy_from_slice(name);
        f.slot = if self.page == UiPage::SavePrompt {
            u16::from(p.target_bank * 3 + p.slot + 1)
        } else {
            u16::from(p.bank * 3 + p.preset + 1)
        };
        f.enabled = node.dsp.active_mask();
        f.empty = node.dsp.empty_mask();
        f.rate = node.dsp.sample_rate;
        f.bypass = p.bypass;
        f.global = if self.page == UiPage::ExpMenu {
            self.exp_draft.draft
        } else {
            node.global
        };
        f.tuner = node.tuner;
        f.drum = node.drum;
        f.midi = node.midi_cfg;
        f.custom = *node.custom_lcd_screen(screen_for(self.page));
        f.stomp = node.stomp_active_mask();
        f.learning = matches!(node.midi_router.learn,
            core150::midi::MidiLearnState::ArmedStomp { .. } |
            core150::midi::MidiLearnState::ArmedParam { .. });
        f.tempo = node.dsp.tempo_bpm;
        f.scene = node.active_scenes.active_scene;
        f.looper = Some(node.looper_status());
        f.dirty = dirty || p.bank_data(p.bank)[p.preset as usize] != patch;
        f.bt = p.bluetooth;
        f.battery_pct = node.battery_pct;
        f.battery_charging = node.battery_charging;
        // The only pedal drives the external route and the generic EXP widget.
        f.exp_raw = node.exp2_raw;
        f.exp2_raw = node.exp2_raw;
        let calibration = if self.exp_cal_step != 0 {
            // The USB monitor and the meter use the last complete pair.
            &node.global
        } else {
            &f.global
        };
        f.exp_pct = exp2_percent(node.exp2_raw, calibration);
        f.exp2_pct = f.exp_pct;
        f.exp1_b = false;
        f.peak = peak.min(100);
        f.out = (core150::dsp::sanitize_meter_peak(node.dsp.output_peak) * 100.).min(100.) as u8;
        f.gr = ((-node.active_gr_db()).clamp(0., 30.) * 10. + 0.5) as u16;
    }
    #[inline(never)]
    pub fn draw<S: LcdSink>(&mut self, sink: &mut S, full: bool, telemetry: Telemetry) {
        let f = &self.frame;
        let sel = f.sel;
        let cats = core::array::from_fn(|i| effect_category_from_id(f.ids[i], i) as u8);
        let mut amp_mix_mask = 0;
        for i in 0..BLOCK_COUNT {
            if is_amp_mix_effect(f.ids[i], i) {
                amp_mix_mask |= 1 << i;
            }
        }
        let mode_toast = if active(self.toast_until, self.now_ms) {
            Some(self.toast)
        } else {
            None
        };
        let tap_active = self.fs.tap_tempo_active;
        let tap_blink = tap_active && ((self.now_ms / 250) & 1) == 0;
        let auto_trim_rem_ms = if active(self.auto_trim_until_ms, self.now_ms) {
            self.auto_trim_until_ms.wrapping_sub(self.now_ms).min(5000) as u16
        } else {
            0
        };
        let flash = if active(self.knob_until, self.now_ms) {
            self.knob
        } else {
            255
        };
        let targets = if self.page == UiPage::BlockParams && !f.native
            && f.global.startup_view == core150::STARTUP_VIEW_CUSTOM && f.custom.screen_enabled()
        {
            f.custom.knob_targets
        } else {
            quick_targets(self.page, &f.global, &f.custom)
        };
        let mut knobs = lcd::build_custom_quick_knobs(
            targets,
            f.global.output_vol,
            f.tempo,
            f.global.input_level_db,
            &f.ids,
            &f.params,
            sel,
            flash,
        );
        for knob in &mut knobs {
            if &knob.label[..knob.label_len as usize] == b"Master" {
                knob.label[..6].copy_from_slice(b"AmpVol");
            }
        }
        if f.native {
            for (k, target) in targets.iter().enumerate() {
                let i = if self.page == UiPage::BlockParams {
                    k
                } else if (core150::QK_BLOCK_P1..=core150::QK_BLOCK_P3).contains(target) {
                    (*target - core150::QK_BLOCK_P1) as usize
                } else {
                    continue;
                };
                let label = [b"GAIN".as_slice(), b"PROFILE", b"OUTPUT"][i];
                let v = f.snap[i];
                let digits = [b'0' + v / 100, b'0' + v / 10 % 10, b'0' + v % 10, b'%'];
                let value = &digits[if v >= 100 {
                    0
                } else if v >= 10 {
                    1
                } else {
                    2
                }..if i == 1 { 3 } else { 4 }];
                knobs[k] = QuickKnobView::new(label, value, v, flash == k as u8);
            }
        }
        let Telemetry {
            usb_configured,
            usb_loop_status,
            usb_loop_diag,
            cpu_pct,
        } = telemetry;
        let ui = LcdUiState {
            slot: f.slot,
            preset_name: &f.name,
            active_mask: if f.bypass { 0 } else { f.enabled },
            empty_mask: f.empty,
            amp_mix_mask,
            amp_mix_active: amp_mix_mask & f.enabled != 0,
            order: &f.order,
            block_categories: &cats,
            block_routes: &f.routes,
            sample_rate: f.rate,
            usb_configured,
            cpu_pct,
            dsp_warn: if cpu_pct >= 88 {
                2
            } else if cpu_pct >= 70 {
                1
            } else {
                0
            },
            tuner_enabled: f.tuner.enabled,
            tuner_mode: f.tuner.mode,
            tuner_midi_note: f.tuner.note_idx,
            tuner_octave: f.tuner.octave,
            tuner_cents: f.tuner.cents,
            tuner_a4_hz: f.tuner.a4_hz,
            tuner_input_src: f.tuner.input_src,
            tuner_offset_cents: f.tuner.offset_cents,
            tuner_flat_semitones: f.tuner.flat_semitones,
            tuner_page: self.tuner_page,
            drum_enabled: f.drum.enabled,
            drum_bpm: f.drum.bpm.min(255) as u8,
            drum_style: f.drum.style,
            drum_subdivision: f.drum.subdivision,
            drum_volume: f.drum.volume,
            drum_sync: f.drum.sync,
            drum_cursor: self.drum_cursor,
            bootloader_mode: false,
            page: self.page,
            selected_block: sel as u8,
            selected_effect_id: f.ids[sel],
            selected_model_label: &f.label,
            block_params: &f.params[sel],
            param_cursor: self.param_cursor,
            param_scroll: self.param_scroll,
            param_editing: self.param_editing,
            global: &f.global,
            usb_loop_status,
            usb_loop_diag,
            ext_host: core150::ext_host::HostView::EMPTY,
            ext_host_cursor: 0,
            global_subpage: self.global_subpage,
            global_cursor: self.global_cursor,
            global_eq_cursor: self.global_eq_cursor,
            exp_cursor: self.exp_cursor,
            exp_pct: f.exp_pct,
            exp_raw: f.exp_raw,
            exp2_pct: f.exp2_pct,
            exp2_raw: f.exp2_raw,
            exp_cal_step: self.exp_cal_step,
            exp_cal_target: 1,
            exp_draft_dirty: self.exp_draft.dirty,
            save_banner: active(self.saved_until, self.now_ms),
            bt_active: f.bt,
            save_name: &self.save_name,
            save_cursor: self.save_cursor,
            meter_level: f.out,
            meter_clip: f.out == 100,
            input_meter_level: f.peak,
            input_meter_peak: f.peak,
            input_meter_clip: f.peak == 100,
            output_meter_peak: f.out,
            fssd_knobs: knobs,
            active_knob_flash: flash,
            custom_lcd: &f.custom,
            custom_eids: Some(&f.ids),
            custom_params: Some(&f.params),
            preset_dirty: f.dirty,
            gr_db_x10: f.gr,
            battery_pct: f.battery_pct,
            battery_charging: f.battery_charging,
            stomp_active_mask: f.stomp,
            midi_learn_active: f.learning,
            clock_bpm: f.tempo,
            midi_cfg: &f.midi,
            ota_pct: None,
            active_scene: f.scene,
            looper: f.looper.unwrap_or_default(),
            cpu_guard_banner: false,
            stomp_help_open: self.stomp_help_open,
            help_page: self.help_page,
            mode_toast,
            tap_tempo_active: tap_active,
            tap_blink_on: tap_blink,
            exp1_b_active: f.exp1_b,
            setlist_name: &f.setlist.name,
            setlist_song_idx: f.setlist.index,
            setlist_song_count: f.setlist.count,
            setlist_now_name: &f.setlist.song.name,
            setlist_next_name: &f.setlist.next_name,
            setlist_preset_idx: f.setlist.song.preset_idx as u16,
            setlist_scene_idx: if f.slot == f.setlist.song.preset_idx as u16 {
                f.scene
            } else {
                f.setlist.song.default_scene
            },
            auto_trim_rem_ms,
            auto_trim_peak: self.auto_trim_peak,
            auto_trim_live_peak: self.auto_trim_live_peak,
            auto_trim_rec_db: core150::recommend_gain_calibration_db(
                self.auto_trim_peak,
                f.global.input_level_db,
            ),
            factory_reset_arm: self.factory_reset_arm,
        };

        lcd::render_gp180_board(
            sink,
            &mut self.cache,
            &ui,
            full || self.dirty_full,
            lcd::Gp180Panel {
                exp: (active(self.exp_until, self.now_ms) && f.exp2_raw <= 4095)
                    .then_some(f.exp2_pct),
                native_snap: f.native,
                master: f.master,
                bypass: f.bypass,
            },
        );
        self.dirty_full = false;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::{fs, path::PathBuf};
    use super::*;
    use alloc::{boxed::Box, format, vec, vec::Vec};
    use core150::CATEGORY_COUNT;

    const GLOBAL: u32 = 1 << 12;
    const BACK: u32 = 1 << 14;
    const A: u32 = 1 << 17;
    const B: u32 = 1 << 18;

    struct Display(Vec<u16>);
    impl LcdSink for Display {
        fn fill_solid(&mut self, x0: u16, y0: u16, x1: u16, y1: u16, color: u16) {
            assert!(
                x0 <= x1 && y0 <= y1 && x1 < 320 && y1 < 240,
                "rectangle ({x0},{y0})..({x1},{y1})"
            );
            for y in y0..=y1 {
                let line = 320 * y as usize;
                self.0[line + x0 as usize..=line + x1 as usize].fill(color);
            }
        }
    }
    struct Panel {
        node: Box<FwNode>,
        p: Player,
        ui: Ui,
        lcd: Display,
        now: u32,
    }
    fn exercise(f: fn(&mut Panel)) {
        // FwNode also contains the whole simulated storage on a desktop.
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(move || {
                let mut n = Box::new(FwNode::new_for_device(core150::Device::Gp180));
                n.seed_opening_preset = false;
                n.init_defaults();
                n.dsp.set_sample_rate(48_000);
                let p = Player::new();
                let patch = p.patch();
                n.dsp.order = patch.order;
                for (slot, cat) in [5, 0, 1, 2, 4, 6, 7, 8, 9, 10, 3, 11]
                    .into_iter()
                    .enumerate()
                {
                    n.try_set_slot_effect_id(slot, core150::default_effect_id_for_category(cat))
                        .unwrap();
                    n.try_set_slot_power(slot, patch.enabled & (1 << slot) != 0)
                        .unwrap();
                }
                configure(&mut n);
                init_jacks(&mut n.global);
                n.active_preset[0x2c..0x3c].copy_from_slice(b"GP-180 1A       ");
                let mut panel = Panel {
                    node: n,
                    p,
                    ui: Ui::new(),
                    lcd: Display(vec![0; 320 * 240]),
                    now: 0,
                };
                panel.scan(0, 0, 0, 0);
                f(&mut panel);
            })
            .unwrap()
            .join()
            .unwrap();
    }
    impl Panel {
        fn scan(&mut self, down: u32, rising: u32, falling: u32, hold: u32) {
            self.now += 20;
            self.ui.input(
                &mut self.node,
                &mut self.p,
                Events {
                    raw: down,
                    down,
                    rising,
                    falling,
                    hold,
                    combo: if down.count_ones() > 1 { down } else { 0 },
                },
                [0; 4],
                self.now,
            );
        }
        fn key(&mut self, key: u32) {
            self.scan(key, key, 0, 0);
            self.scan(0, 0, key, 0);
        }
        fn hold(&mut self, key: u32) {
            self.scan(key, key, 0, 0);
            self.now += 620;
            self.scan(key, 0, 0, key);
            self.scan(0, 0, key, 0);
        }
        fn dial(&mut self, k: usize, delta: i8) {
            self.now += 25;
            let mut ticks = [0; 4];
            ticks[k] = delta;
            self.ui.input(
                &mut self.node,
                &mut self.p,
                Events::default(),
                ticks,
                self.now,
            );
        }
        fn mode(&mut self, mode: u8) {
            self.ui.mode(&mut self.node, &mut self.p, mode, self.now);
            assert_eq!(self.ui.mode_index(), mode);
        }
        fn capture(&mut self, page: UiPage, name: &str) {
            assert_eq!(self.ui.page, page, "{name}");
            self.now += 1100;
            self.ui
                .snapshot(&self.node, &self.p, self.now, 0, self.node.preset_dirty());
            self.ui.draw(&mut self.lcd, true, Telemetry::default());
            assert!(self.lcd.0.iter().filter(|&&v| v != self.lcd.0[0]).count() > 1000);
            self.ui.draw(&mut self.lcd, false, Telemetry::default());
            if !name.is_empty() {
                if let Some(path) = std::env::var_os("GP180_UI_CAPTURE") {
                    let dir = PathBuf::from(path);
                    fs::create_dir_all(&dir).unwrap();
                    let mut out = b"P6\n320 240\n255\n".to_vec();
                    for &v in &self.lcd.0 {
                        out.extend_from_slice(&[
                            ((v >> 11) * 255 / 31) as u8,
                            (((v >> 5) & 63) * 255 / 63) as u8,
                            ((v & 31) * 255 / 31) as u8,
                        ]);
                    }
                    fs::write(dir.join(format!("{name}.ppm")), out).unwrap();
                }
            }
        }
        fn check_incremental(&mut self, step: &str) {
            self.ui
                .snapshot(&self.node, &self.p, self.now, 0, self.node.preset_dirty());
            self.ui.draw(&mut self.lcd, false, Telemetry::default());
            let mut fresh = Display(vec![0; 320 * 240]);
            self.ui.draw(&mut fresh, true, Telemetry::default());
            let mut diffs = self
                .lcd
                .0
                .iter()
                .zip(&fresh.0)
                .enumerate()
                .filter(|(_, (a, b))| a != b);
            if let Some((i, _)) = diffs.next() {
                panic!(
                    "{step}: {} stale pixels, first at ({},{})",
                    1 + diffs.count(),
                    i % 320,
                    i / 320
                );
            }
        }
        fn category(&mut self, cat: i8, row: i8) {
            self.key(GLOBAL);
            self.dial(0, cat);
            self.key(PARA);
            self.dial(0, row);
            assert_eq!(self.ui.global_subpage, Some(cat as u8));
            assert_eq!(self.ui.global_cursor, row as u8);
        }
        fn leave_global(&mut self) {
            self.key(BACK);
            assert_eq!(self.ui.page, UiPage::GlobalMenu);
            self.key(BACK);
            assert_eq!(self.ui.global_subpage, None);
            self.key(BACK);
            assert_eq!(self.ui.page, UiPage::Home);
        }
    }

    #[test]
    fn physical_knobs_models_chain_native_and_overlays() {
        exercise(|x| {
            x.capture(UiPage::Home, "01-Home");
            let amp = x.node.dsp.slots[4].effect_id;
            x.key(PARA);
            x.capture(UiPage::BlockParams, "02-Amp");
            let row = core150::block_para_model_desc_index(amp, 4).unwrap();
            x.dial(0, row as i8);
            x.key(PARA);
            x.dial(0, 1);
            assert_ne!(x.node.dsp.slots[4].effect_id, amp);
            x.key(PARA);
            x.key(BACK);
            x.hold(PARA);
            x.capture(UiPage::EditChain, "03-Chain");
            let pos = x.p.patch().position(4);
            x.dial(1, 1);
            assert_eq!(x.p.patch().position(4), pos + 1);
            x.dial(1, -1);
            let before = x.node.dsp.slots[4].effect_id;
            x.dial(2, 1);
            assert_ne!(x.node.dsp.slots[4].effect_id, before);
            x.dial(3, 1);
            assert_eq!(x.node.dsp.routes[4], 1);
            x.key(BACK);
            x.key(1 << 8);
            assert_eq!(x.p.selected, 8);
            x.key(1 << 8);
            x.capture(UiPage::BlockParams, "04-Delay");
            let on = x.node.dsp.slots[8].enabled;
            let delay = x.node.dsp.slots[8].effect_id;
            x.hold(1 << 8);
            assert_eq!(x.node.dsp.slots[8].enabled, on);
            assert!(x.ui.param_editing);
            x.dial(0, 1);
            assert_ne!(x.node.dsp.slots[8].effect_id, delay);
            x.capture(UiPage::BlockParams, "29-SelectModel");
            x.key(PARA);
            x.key(1 << 8);
            assert_ne!(x.node.dsp.slots[8].enabled, on);
            x.key(BACK);
            x.key(1 << 3);
            x.dial(0, 1);
            assert_eq!(x.p.selected, SNAP);
            let before = x.p.patch();
            x.dial(1, 1);
            x.key(PARA);
            x.dial(2, 1);
            x.dial(3, 1);
            assert_eq!(x.p.patch().params[10], before.params[10] + 2);
            assert_eq!(x.p.patch().profile, before.profile + 1);
            assert_eq!(x.p.patch().output, before.output + 2);
            x.capture(UiPage::BlockParams, "05-SnapTone");
            x.key(BACK);
            x.key(1 << 13);
            x.capture(UiPage::SavePrompt, "30-Save");
            assert!(x.p.save_open);
            x.key(BACK);
            let page = x.ui.page;
            assert!(!x.p.save_open);
            let old = x.p.bluetooth;
            x.key(BT);
            assert_eq!(x.p.bluetooth, !old);
            x.capture(page, "31-BT");
            x.key(BT);
            assert_eq!(x.p.bluetooth, old);
            assert_eq!(x.ui.page, page);
        });
    }
    #[test]
    fn global_and_subpages_with_physical_buttons() {
        exercise(|x| {
            x.key(GLOBAL);
            x.capture(UiPage::GlobalMenu, "06-Global");
            for cat in 0..GLOBAL_CATEGORY_COUNT {
                x.key(PARA);
                for (i, &item) in global_category_items(cat as u8).iter().enumerate() {
                    assert_eq!(
                        global_subpage_item_idx(cat as u8, x.ui.global_cursor),
                        item as usize
                    );
                    x.capture(
                        UiPage::GlobalMenu,
                        if i == 0 {
                            [
                                "07-Audio",
                                "08-Calib",
                                "09-Midi",
                                "10-Engine",
                                "11-LooperMenu",
                                "12-System",
                            ][cat]
                        } else {
                            ""
                        },
                    );
                    x.dial(0, 1);
                }
                x.key(BACK);
                x.dial(0, 1);
            }
            x.key(BACK);
            x.category(0, 11);
            x.key(PARA);
            x.capture(UiPage::GlobalEqMenu, "13-Eq");
            x.leave_global();
            x.category(1, 1);
            x.key(PARA);
            x.capture(UiPage::AutoTrimWizard, "14-AutoTrim");
            x.leave_global();
            x.category(2, 5);
            x.key(PARA);
            x.capture(UiPage::ExpMenu, "15-Expression");
            x.leave_global();
            x.category(5, 2);
            x.key(PARA);
            x.capture(UiPage::QuickKnobMenu, "16-QuickKnobs");
            let initial = x.node.global.home_quick_knobs;
            x.key(PARA);
            x.dial(0, 1);
            x.key(PARA);
            assert_ne!(x.node.global.home_quick_knobs[0], initial[0]);
            x.dial(0, 9);
            x.key(PARA);
            assert_eq!(x.node.global.home_quick_knobs, initial);
            x.leave_global();
            x.category(5, 7);
            x.key(PARA);
            for i in 0..HELP_GUIDE_PAGES {
                assert_eq!(x.ui.help_page, i);
                x.capture(UiPage::HelpGuide, &format!("17-Help-{}", i + 1));
                x.key(PARA);
            }
            x.leave_global();
            x.category(5, 1);
            x.key(PARA);
            x.key(BACK);
            x.key(BACK);
            x.capture(UiPage::CustomMain, "18-Custom");
        });
    }
    #[test]
    fn tap_hold_drum_menu_and_sync_follow_the_original_controls() {
        exercise(|x| {
            x.node.drum.sync = true;
            x.node.dsp.tempo_bpm = 235;
            x.scan(DRUM, DRUM, 0, 0);
            assert!(!x.p.drum);
            x.scan(0, 0, DRUM, 0);
            assert!(x.p.drum);
            assert_eq!(x.ui.page, UiPage::Home);
            assert_eq!(x.node.dsp.tempo_bpm, x.p.bpm as u16);
            x.hold(DRUM);
            assert_eq!(x.ui.page, UiPage::DrumMenu);
            assert!(x.p.drum);
            x.key(PARA);
            assert!(!x.p.drum && !x.ui.param_editing);
            x.dial(0, -1);
            assert_eq!(x.ui.drum_cursor, 5);
            x.key(PARA);
            assert!(!x.node.drum.sync && !x.ui.param_editing);
            x.key(PARA);
            x.dial(2, 5);
            assert_eq!(x.node.dsp.tempo_bpm, x.p.bpm as u16);
            x.hold(DRUM);
            assert_eq!(x.ui.page, UiPage::Home);
            assert!(!x.p.drum);
        });
    }
    #[test]
    fn external_expression_calibration_is_atomic_and_handles_reversed_trs() {
        exercise(|x| {
            assert_eq!(x.node.global.ext_jack_mode, 1);
            assert_eq!(x.node.global.exp_source, 1);
            let orig = x.node.global;
            x.node.exp2_raw = 3400;
            x.scan(0, 0, 0, 0);
            x.category(2, 5);
            x.key(PARA);
            x.dial(0, 5);
            x.key(PARA);
            assert_eq!(x.ui.exp_cal_step, 1);
            x.key(PARA);
            assert_eq!(x.ui.exp_cal_step, 2);
            x.key(SAVE);
            assert_eq!(x.ui.exp_cal_step, 2); // no travel
            assert!(!x.p.save_open);
            x.key(BACK);
            assert_eq!(x.ui.exp_cal_step, 0);
            assert_eq!(x.node.global.exp2_cal_min, orig.exp2_cal_min);
            assert_eq!(x.node.global.exp2_cal_max, orig.exp2_cal_max);
            x.key(PARA);
            x.key(SAVE);
            x.node.exp2_raw = 200;
            x.capture(UiPage::ExpMenu, "15a-Expression-toe");
            assert_eq!(x.ui.frame.exp2_raw, 200);
            assert_eq!(x.ui.frame.exp2_pct, exp2_percent(200, &orig));
            x.key(PARA);
            assert_eq!(x.ui.exp_cal_step, 0);
            let mut bytes = [0; GlobalSettings::WIRE_LEN];
            x.node.global.encode(&mut bytes);
            let g = GlobalSettings::decode(&bytes).unwrap();
            assert_eq!((g.exp2_cal_min, g.exp2_cal_max), (3400, 200));
            for (raw, pct) in [(4095, 0), (3400, 0), (1800, 50), (200, 100), (0, 100)] {
                assert_eq!(exp2_percent(raw, &g), pct);
            }
            x.dial(0, 4);
            assert_eq!(x.ui.exp_cursor, 0); // skip internal pedal and toe switch
        });
    }

    #[test]
    fn incremental_expression_menu_matches_clean_frame() {
        exercise(|x| {
            x.category(2, 5);
            x.key(PARA);
            x.capture(UiPage::ExpMenu, "");
            for _ in 0..3 {
                x.dial(2, 1);
                x.check_incremental("K2 Jack 2");
            }
            x.key(PARA);
            x.check_incremental("Apply Jack 2");
            x.key(PARA);
            for _ in 0..3 {
                x.dial(0, -1);
                x.check_incremental("PARA Jack 2");
            }
            x.key(BACK);
            x.check_incremental("Undo Jack 2");
            for _ in 0..2 {
                x.dial(1, 1);
                x.check_incremental("Jack 1");
            }
            for _ in 0..8 {
                x.dial(3, 1);
                x.check_incremental("EXP target");
            }
            x.key(BACK);
            x.dial(0, 3);
            x.node.exp2_raw = 250;
            x.key(PARA);
            x.check_incremental("EXP heel");
            x.key(PARA);
            x.node.exp2_raw = 3200;
            x.check_incremental("EXP toe");
            x.key(BACK);
            x.check_incremental("EXP cancel");
        });
    }

    #[test]
    fn incremental_global_menu_matches_clean_frame() {
        exercise(|x| {
            x.key(GLOBAL);
            x.capture(UiPage::GlobalMenu, "");
            for cat in 0..GLOBAL_CATEGORY_COUNT {
                x.key(PARA);
                for &item in global_category_items(cat as u8) {
                    x.check_incremental(&format!("GLOBAL item {item}"));
                    if matches!(item, 0 | 1 | 9 | 10 | 17) {
                        x.key(PARA);
                        x.check_incremental(&format!("GLOBAL edit {item}"));
                        x.dial(0, 1);
                        x.check_incremental(&format!("GLOBAL change {item}"));
                        x.key(PARA);
                    }
                    x.dial(0, 1);
                }
                x.key(BACK);
                x.dial(0, 1);
            }
        });
    }

    #[test]
    fn incremental_eq_menu_matches_clean_frame() {
        exercise(|x| {
            x.category(0, 11);
            x.key(PARA);
            x.capture(UiPage::GlobalEqMenu, "");
            for i in 0..GLOBAL_EQ_MENU_ITEMS {
                x.key(PARA);
                x.check_incremental(&format!("EQ item {i}"));
                if x.ui.param_editing {
                    x.dial(0, 5);
                    x.check_incremental(&format!("EQ item {i} change"));
                    x.key(PARA);
                }
                x.dial(0, 1);
            }
        });
    }

    #[test]
    fn incremental_block_menu_matches_clean_frame() {
        exercise(|x| {
            x.key(PARA);
            x.capture(UiPage::BlockParams, "");
            for knob in 1..=3 {
                for d in [1, -1, 10, -10, 50, -50] {
                    x.dial(knob, d);
                    x.check_incremental(&format!("AMP K{knob} {d}"));
                }
            }
            for slot in 0..10 {
                x.hold(1 << slot);
                let id = x.node.dsp.slots[slot].effect_id;
                let cat = effect_category_from_id(id, slot);
                for i in 0..core150::model_count(cat) {
                    x.dial(0, 1);
                    x.check_incremental(&format!("Slot {slot} model {i}"));
                }
            }
        });
    }

    #[test]
    fn jack_selection_is_staged_and_midi_input_cannot_drive_expression() {
        exercise(|x| {
            x.node.global.exp2_target = 3;
            x.node.global.output_vol = 64;
            x.node.exp2_raw = 2046;
            x.scan(0, 0, 0, 0);
            x.category(2, 5);
            x.key(PARA);
            assert_eq!(x.node.global.output_vol, 64);
            x.key(PARA);
            x.dial(0, 1);
            assert_eq!(x.node.global.ext_jack_mode, 1);
            x.key(BACK);
            assert_eq!(x.ui.exp_draft.draft.ext_jack_mode, 1);
            x.dial(1, 1);
            x.key(PARA);
            assert_eq!(x.node.global.ext_jack_mode, 2);
            x.node.exp2_raw = 4095;
            x.scan(0, 0, 0, 0);
            assert_eq!(x.node.global.output_vol, 64);
            x.dial(2, 2);
            x.key(PARA);
            let mut bytes = [0; GlobalSettings::WIRE_LEN];
            x.node.global.encode(&mut bytes);
            let mut restored = GlobalSettings::decode(&bytes).unwrap();
            init_jacks(&mut restored);
            assert_eq!(restored.ext_jack_mode, 2);
            assert_eq!(external_fs_mode(&restored), 2);
            x.node.exp2_raw = u16::MAX;
            x.dial(1, 1);
            x.key(PARA);
            assert_eq!(x.node.global.ext_jack_mode, 1);
            assert_eq!(x.node.global.output_vol, 64);
            x.node.exp2_raw = 32;
            x.scan(0, 0, 0, 0);
            assert_eq!(x.node.global.output_vol, 64); // first sample does not jump
            x.node.exp2_raw = 2046;
            x.scan(0, 0, 0, 0);
            assert_eq!(x.node.global.output_vol, 50);
            assert_eq!(x.node.exp1_raw, u16::MAX);
        });
    }

    #[test]
    fn expression_uses_external_auto_engage_and_snaps_end_points() {
        exercise(|x| {
            x.node.global.exp2_target = 1;
            x.node.global.exp2_auto_engage = 10;
            x.node.try_set_slot_power(2, false).unwrap();
            let mut send = |raw| {
                x.node.exp2_raw = raw;
                x.scan(0, 0, 0, 0);
                let wah = &x.node.dsp.slots[2];
                (wah.enabled, wah.params[0].round() as u8)
            };
            send(32);
            assert_eq!(send(234), (false, 5));
            assert_eq!(send(2046), (true, 50));
            assert_eq!(send(4039), (true, 99));
            assert_eq!(send(4060), (true, 100));
            assert_eq!(send(53), (false, 1));
            assert_eq!(send(32), (false, 0));
        });
    }

    #[test]
    fn eq_switches_apply_without_entering_value_edit() {
        exercise(|x| {
            x.category(0, 11);
            x.key(PARA);
            let enabled = x.node.global.eq_enabled;
            x.key(PARA);
            assert_ne!(x.node.global.eq_enabled, enabled);
            assert!(!x.ui.param_editing);
            x.dial(0, 1);
            let post = x.node.global.eq_post;
            x.key(PARA);
            assert_ne!(x.node.global.eq_post, post);
            assert!(!x.ui.param_editing);
            x.dial(0, 1);
            x.key(PARA);
            assert!(x.ui.param_editing);
            x.key(PARA);
            for row in [4, 14] {
                for _ in x.ui.global_eq_cursor..row {
                    x.dial(0, 1);
                }
                assert_eq!(x.ui.global_eq_cursor, row);
                let before = x.node.global.eq_band_types;
                x.key(PARA);
                assert_ne!(x.node.global.eq_band_types, before);
                assert!(!x.ui.param_editing);
            }
        });
    }
    #[test]
    fn auto_trim_captures_between_frames_and_restarts_on_para() {
        exercise(|x| {
            x.category(1, 1);
            x.node.dsp.raw_adc_peak_hold_ui = 0.9;
            x.key(PARA);
            assert_eq!(x.ui.auto_trim_peak, 0.);
            x.dial(3, 99);
            assert_eq!(x.node.global.input_level_db, 20);
            x.dial(3, -99);
            assert_eq!(x.node.global.input_level_db, -20);
            x.dial(3, 20);
            x.node.dsp.raw_adc_peak_hold_ui = 0.5;
            x.node.dsp.raw_adc_peak_hold_host = 0.7;
            x.scan(0, 0, 0, 0);
            assert_eq!(x.ui.auto_trim_peak, 0.5);
            assert_eq!(x.node.dsp.raw_adc_peak_hold_host, 0.7);
            x.dial(0, 1);
            assert_eq!(x.ui.auto_trim_peak, 0.);
            assert_eq!(x.ui.auto_trim_until_ms, x.now + 5000);
            x.key(PARA);
            assert_eq!(x.ui.page, UiPage::AutoTrimWizard);
            assert_eq!(x.ui.toast, b"STRUM GUITAR");
            x.node.dsp.raw_adc_peak_hold_ui = 0.125;
            x.scan(0, 0, 0, 0);
            x.now += 5000;
            x.scan(0, 0, 0, 0);
            x.node.dsp.raw_adc_peak_hold_ui = 0.9;
            x.key(PARA);
            assert_eq!(x.ui.page, UiPage::Home);
            assert_eq!(x.ui.toast, b"GAIN APPLIED");
            assert_eq!(
                x.node.global.input_level_db,
                core150::recommend_gain_calibration_db(0.125, 0)
            );
        });
    }
    #[test]
    fn battery_changes_only_its_field_and_clears_the_previous_value() {
        fn sweep(x: &mut Panel, [left, top, right, bottom]: [usize; 4]) {
            x.node.battery_pct = 255;
            x.node.battery_charging = false;
            x.capture(x.ui.page, "");
            // Include 255 → 100 (distinct cache keys), charging alone and
            // proportional labels shrinking from "100%+" to "9%" and "0%".
            for (pct, charging) in [(100, false), (100, true), (9, false), (0, false), (255, false)] {
                let old = x.lcd.0.clone();
                x.node.battery_pct = pct;
                x.node.battery_charging = charging;
                x.check_incremental("battery readout");
                assert!(old != x.lcd.0, "missing battery change on {:?}", x.ui.page);
                for (i, _) in old.iter().zip(&x.lcd.0).enumerate().filter(|(_, (a, b))| a != b) {
                    assert!((left..right).contains(&(i % 320)) && (top..bottom).contains(&(i / 320)),
                        "battery overlapped another control at {},{} on {:?}", i % 320, i / 320, x.ui.page);
                }
            }
        }
        exercise(|x| {
            sweep(x, [261, 15, 320, 26]);
            x.mode(4);
            sweep(x, [261, 15, 320, 26]);
            x.node.battery_pct = 73;
            x.node.battery_charging = true;
            x.capture(UiPage::SetlistDeck, "38-Battery-Charging");
            x.mode(1);
            sweep(x, [261, 9, 320, 20]);
            x.mode(0);
            x.node.global.startup_view = core150::STARTUP_VIEW_SIMPLIFIED;
            sweep(x, [265, 11, 319, 22]);
            x.node.global.startup_view = core150::STARTUP_VIEW_CUSTOM;
            for (template, bounds) in [(0, [248, 17, 316, 28]), (3, [281, 4, 316, 28])] {
                x.node.set_custom_lcd_screen(0, CustomLcdLayout::factory_template(template));
                x.node.pending_lcd_view_activate = true;
                x.scan(0, 0, 0, 0);
                assert_eq!(x.ui.page, UiPage::CustomMain);
                sweep(x, bounds);
            }
        });
    }

    #[test]
    fn live_set_header_does_not_mix_bpm_with_telemetry() {
        exercise(|x| {
            x.mode(4);
            x.capture(UiPage::SetlistDeck, "");
            let initial = x.lcd.0.clone();
            for (cpu_pct, master) in [(98, 100), (74, 0), (10, 42)] {
                x.p.volume = master;
                x.p.bluetooth = !x.p.bluetooth;
                x.ui.snapshot(&x.node, &x.p, x.now, 0, false);
                assert!(!x.ui.dirty_full);
                let telemetry = Telemetry {
                    cpu_pct,
                    usb_configured: x.p.bluetooth,
                    ..Telemetry::default()
                };
                x.ui.draw(&mut x.lcd, false, telemetry);
                for y in 0..26 {
                    let left = y * 320;
                    assert_eq!(initial[left..left + 224], x.lcd.0[left..left + 224]);
                }
                let mut fresh = Display(vec![0; 320 * 240]);
                x.ui.draw(&mut fresh, true, telemetry);
                assert!(fresh.0 == x.lcd.0, "incremental CPU {cpu_pct}, master {master}");
            }
        });
    }

    #[test]
    fn suite_custom_screens_map_panel_keys_knobs_pages_and_update_live() {
        use core150::CustomBtnAction as Action;
        exercise(|x| {
            let mut home = CustomLcdLayout::factory_template(3);
            home.btn_map = [
                Action::CustomPageNext as u8,
                Action::QuickKnobEdit as u8,
                Action::CustomPagePrev as u8,
                Action::StompDeckFssd as u8,
            ];
            home.widgets[0].set_page(1);
            home.widgets[1].set_page(2);
            x.node.set_custom_lcd_screen(0, home);
            let mut fx = CustomLcdLayout::factory_template_for_screen(2, 1);
            fx.knob_targets[0] = core150::QK_BPM;
            x.node.set_custom_lcd_screen(1, fx);
            x.node.set_custom_lcd_screen(2, CustomLcdLayout::factory_template_for_screen(4, 2));
            x.node.global.startup_view = core150::STARTUP_VIEW_CUSTOM;
            x.node.pending_lcd_view_activate = true;
            x.scan(0, 0, 0, 0);
            assert!(!x.node.pending_lcd_view_activate);
            x.capture(UiPage::CustomMain, "35-Suite-Home");
            let initial = x.lcd.0.clone();
            x.hold(PARA);
            assert_eq!(x.ui.param_cursor, 3);
            x.check_incremental("custom page next");
            assert!(x.lcd.0 != initial);
            x.key(BACK);
            assert_eq!(x.ui.param_cursor, 0);
            x.check_incremental("custom page prev");
            assert!(x.lcd.0 == initial);
            x.key(PARA);
            x.capture(UiPage::BlockParams, "36-Suite-FX");
            assert_eq!(x.ui.frame.custom.screen_id, 1);
            let bpm = x.node.dsp.tempo_bpm;
            x.dial(1, 3);
            assert_eq!(x.node.dsp.tempo_bpm, bpm + 3);
            fx.flags = 0;
            x.node.set_custom_lcd_screen(1, fx);
            x.check_incremental("disable custom editor in place");
            x.key(BACK);
            x.key(GLOBAL);
            x.capture(UiPage::StompGig, "37-Suite-Stomp");
            assert_eq!(x.ui.frame.custom.screen_id, 2);
            let bpm = x.node.dsp.tempo_bpm;
            x.dial(2, 3);
            assert_eq!(x.node.dsp.tempo_bpm, bpm + 3);
            x.hold(PARA);
            x.check_incremental("show guide on custom stomp");
            x.key(C);
            x.check_incremental("tap while guide open");
            x.key(BACK);
            x.check_incremental("close guide on custom stomp");
        });
    }

    #[test]
    fn setlist_uses_upstream_songs_and_never_aliases_physical_banks() {
        exercise(|x| {
            x.mode(4);
            x.capture(UiPage::SetlistDeck, "27-Setlist");
            assert_eq!(x.ui.frame.setlist.count, 4);
            assert_eq!(x.ui.frame.setlist.song.name_str(), "Opening Riff");
            assert!(x.ui.frame.setlist.next_name.starts_with(b"Clean Verse"));
            x.dial(0, -1);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::Jump(0, 3)));
            x.dial(1, 1);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::Jump(1, 0)));
            x.node.global.active_setlist_idx = 1;
            x.capture(UiPage::SetlistDeck, "34-Setlist-Empty");
            assert_eq!(x.ui.frame.setlist.count, 0);
            assert_eq!(x.ui.frame.setlist.next_name, [0; 16]);
            x.key(PARA);
            assert_eq!(x.ui.page, UiPage::Home);
            x.key(BACK);
            assert_eq!(x.ui.page, UiPage::SetlistDeck);
            x.node.global.active_setlist_idx = 0;
            x.node.global.active_song_idx = 3;
            x.capture(UiPage::SetlistDeck, "");
            assert!(x.ui.frame.setlist.next_name.starts_with(b"Opening Riff"));
            x.hold(PARA);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::Jump(0, 3)));
            x.hold(C);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::NextScene));
            assert_eq!(x.node.last_tap_ms, 0);
            x.key(C);
            x.now += 560;
            x.key(C);
            assert_eq!(x.p.bpm, 100);
            x.node.global.setlist_in_cycle = false;
            x.mode(2);
            x.hold(B);
            assert_eq!(x.ui.mode_index(), 0);
            x.node.global.setlist_in_cycle = true;
            x.mode(2);
            x.hold(B);
            assert_eq!(x.ui.mode_index(), 4);
            x.hold(B);
            assert_eq!(x.ui.mode_index(), 0);
        });
    }
    #[test]
    fn linear_navigation_reaches_all_99_slots() {
        exercise(|x| {
            x.mode(1);
            for slot in 0..99 {
                assert_eq!(x.p.bank * 3 + x.p.preset, slot);
                x.dial(0, 1);
            }
            assert_eq!((x.p.bank, x.p.preset), (0, 0));
            x.dial(0, -1);
            x.mode(0);
            x.key(A);
            assert_eq!((x.p.bank, x.p.preset), (32, 0));
            x.key(B);
            assert_eq!((x.p.bank, x.p.preset), (32, 1));
            x.key(C);
            assert_eq!((x.p.bank, x.p.preset), (32, 2));
            x.capture(UiPage::Home, "35-Home-33C");
            x.mode(1);
            x.dial(0, 1);
            assert_eq!((x.p.bank, x.p.preset), (0, 0));
            x.dial(0, -1);
            assert_eq!((x.p.bank, x.p.preset), (32, 2));
            x.mode(3);
            x.key(A);
            assert_eq!((x.p.bank, x.p.preset), (0, 0));
            x.node.global.exp1_toe_cal_raw = 2;
            x.key(1 << 24);
            assert_eq!((x.p.bank, x.p.preset), (32, 2));
            x.key(1 << 25);
            assert_eq!((x.p.bank, x.p.preset), (0, 0));
        });
    }

    #[test]
    fn real_footswitch_sequences() {
        exercise(|x| {
            x.key(B);
            assert_eq!(x.p.preset, 1);
            x.key(C);
            assert_eq!(x.p.preset, 2);
            x.key(A);
            assert_eq!(x.p.preset, 0);
            x.key(A | B);
            assert!(x.node.tuner.enabled);
            x.capture(UiPage::Home, "19-Tuner");
            x.key(PARA);
            x.capture(UiPage::Home, "20-Tuner2");
            x.key(B);
            assert!(!x.node.tuner.enabled);
            x.hold(A | B);
            x.capture(UiPage::Looper, "21-Looper");
            x.key(BACK);
            x.key(DRUM);
            assert!(x.p.drum);
            assert_eq!(x.ui.page, UiPage::Home);
            x.hold(DRUM);
            x.capture(UiPage::DrumMenu, "22-Drums");
            let bpm = x.p.bpm;
            x.dial(2, 3);
            assert_eq!(x.p.bpm, bpm + 3);
            x.key(DRUM);
            assert!(!x.p.drum);
            x.key(BACK);
            x.hold(B);
            assert_eq!(x.ui.mode_index(), 1);
            x.capture(UiPage::StompGig, "23-Stomp");
            for (key, slot) in [(A, 3), (B, 7)] {
                let on = x.node.dsp.slots[slot].enabled;
                x.key(key);
                assert_ne!(x.node.dsp.slots[slot].enabled, on);
            }
            let delay = x.node.dsp.slots[8].enabled;
            x.key(C);
            x.now += 560;
            x.key(C);
            assert_eq!(x.p.bpm, 100);
            assert_eq!(x.node.dsp.slots[8].enabled, delay);
            x.hold(PARA);
            x.capture(UiPage::StompGig, "24-StompHelp");
            x.mode(2);
            let scene = x.node.active_scenes.active_scene;
            x.key(B);
            assert_eq!(x.node.active_scenes.active_scene, (scene + 1) % 4);
            x.capture(UiPage::Home, "25-Scene");
            x.key(A);
            assert_eq!(x.node.active_scenes.active_scene, scene);
            x.mode(3);
            x.key(A);
            assert_eq!(x.p.preset, 1);
            x.key(B);
            assert_eq!(x.node.active_scenes.active_scene, (scene + 1) % 4);
            x.capture(UiPage::Home, "26-Hybrid");
            x.key(C);
            x.now += 710;
            x.key(C);
            assert_eq!(x.p.bpm, 80);
            x.node.midi_cfg.stomps[2].targets[0].kind = StompTargetKind::BlockBypass as u8;
            let delay = x.node.dsp.slots[8].enabled;
            x.key(C);
            assert_ne!(x.node.dsp.slots[8].enabled, delay);
            x.mode(4);
            x.capture(UiPage::SetlistDeck, "");
            x.key(B);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::Jump(0, 1)));
            x.key(A);
            assert_eq!(x.ui.setlist_action.take(), Some(SetlistAction::Jump(0, 3)));
        });
    }
    #[test]
    fn simplified_para_changes_one_model_or_page_and_keeps_knob_focus() {
        exercise(|x| {
            x.node.global.startup_view = core150::STARTUP_VIEW_SIMPLIFIED;
            x.key(PARA);
            assert_eq!(x.ui.page, UiPage::BlockParams);
            assert_eq!(x.ui.selected, 4);
            x.key(PARA);
            assert_eq!(x.ui.param_cursor, 3);
            x.dial(0, 3);
            assert_eq!(
                x.node.dsp.slots[4].effect_id,
                core150::effect_id_for_model(4, 1)
            );
            assert_eq!(x.ui.param_cursor, 3);

            // A regular NAM in slot 4 has its slot selector on page 3, K1.
            x.node
                .try_set_slot_effect_id(4, core150::effect_id_for_model(3, 0))
                .unwrap();
            x.ui.reset_edit();
            x.key(PARA);
            x.key(PARA);
            x.dial(1, 2);
            assert_eq!(x.node.dsp.slots[4].params[core150::NAM_SLOT_PARAM_IDX], 3.0);
            assert_eq!(x.ui.param_cursor, 6);
            x.dial(0, -3);
            assert_eq!(x.node.dsp.slots[4].params[core150::NAM_SLOT_PARAM_IDX], 2.0);
            assert_eq!(x.ui.param_cursor, 6);
            x.key(PARA);
            x.key(PARA);
            assert_eq!(x.ui.param_cursor, 0);

            // User effects have multiple pages and no model selector.
            let user = core150::user_fx_effect_id(core150::USER_FX_CAT_PRE, 0);
            x.node.try_set_slot_effect_id(4, user).unwrap();
            x.dial(0, 3);
            assert_eq!(x.ui.param_cursor, 3);
            assert!(!x.ui.param_editing);
        });
    }

    #[test]
    fn mode_wrap_repaints_backdrop_and_bt_keeps_the_editor_open() {
        exercise(|x| {
            x.capture(UiPage::Home, "");
            let baseline = x.lcd.0.clone();
            for i in 1..=5 {
                if i == 3 {
                    x.hold(MODE);
                } else {
                    x.key(MODE);
                }
                assert_eq!(x.ui.mode_index(), i % 5);
                x.ui.snapshot(&x.node, &x.p, x.now, 0, x.node.preset_dirty());
                x.ui.draw(&mut x.lcd, false, Telemetry::default());
            }
            x.now += MODE_TOAST_MS + 1;
            x.ui.snapshot(&x.node, &x.p, x.now, 0, x.node.preset_dirty());
            x.ui.draw(&mut x.lcd, false, Telemetry::default());
            assert_eq!(x.ui.page, UiPage::Home);
            assert!(baseline == x.lcd.0, "stale pixels after the MODE toast");
            let was_bypassed = x.p.bypass;
            x.key(BACK);
            assert_eq!(x.p.bypass, was_bypassed);
            x.key(PARA);
            x.dial(0, 2);
            let cursor = x.ui.param_cursor;
            x.key(BT);
            assert!(x.p.bluetooth);
            assert_eq!(x.ui.page, UiPage::BlockParams);
            assert_eq!(x.ui.param_cursor, cursor);
            x.key(BT);
            assert!(!x.p.bluetooth);
        });
    }

    #[test]
    fn save_rename_is_a_draft_until_confirmed_and_returns_to_the_editor() {
        exercise(|x| {
            let original = x.node.preset_snapshot();
            x.key(PARA);
            x.key(SAVE);
            x.dial(2, -1);
            assert_eq!((x.p.target_bank, x.p.slot), (32, 2));
            x.capture(UiPage::SavePrompt, "33-Save-33C");
            assert_eq!(x.ui.frame.slot, 99);
            x.dial(2, 1);
            assert_eq!((x.p.target_bank, x.p.slot), (0, 0));
            x.ui.snapshot(&x.node, &x.p, x.now, 0, false);
            x.ui.draw(&mut x.lcd, false, Telemetry::default());
            let incremental = x.lcd.0.clone();
            x.ui.draw(&mut x.lcd, true, Telemetry::default());
            assert!(
                incremental == x.lcd.0,
                "stale pixels after wrapping from 33C"
            );
            x.dial(0, 1);
            x.key(PARA);
            x.dial(3, 2);
            assert_eq!(&x.ui.save_name[..2], b"HR");
            x.dial(1, -2);
            assert_eq!(x.ui.save_cursor, 15);
            x.key(PARA);
            assert_eq!(x.ui.save_cursor, 0);
            x.key(BACK);
            assert!(original.matches(&x.node));
            assert_eq!(x.ui.page, UiPage::BlockParams);
            assert!(!x.p.save_open);
            x.key(SAVE);
            assert_eq!(&x.ui.save_name[..2], b"GP");
            x.dial(2, 4);
            x.dial(3, 1);
            x.capture(UiPage::SavePrompt, "32-Rename");
            assert_eq!(x.ui.frame.slot, 5);
            x.key(SAVE);
            assert!(x.p.commit);
            x.p.saved(false);
            x.ui.saved(&mut x.p, false, x.now);
            assert!(original.matches(&x.node));
            assert_eq!(x.ui.page, UiPage::SavePrompt);
            assert_eq!(x.ui.save_name[0], b'H');
            x.key(SAVE);
            let mut name = [0; 16];
            x.ui.write_name(&mut name);
            assert_eq!(&name[..9], b"HP-180 1A");
            x.p.saved(true);
            x.ui.saved(&mut x.p, true, x.now);
            assert!(active(x.ui.saved_until, x.now));
            assert!(!active(x.ui.saved_until, x.now + 1201));
            assert_eq!(x.ui.page, UiPage::BlockParams);
            assert_eq!((x.p.bank, x.p.preset), (1, 1));
        });
    }

    #[test]
    fn global_button_closes_nested_menus_and_mode_preserves_custom_layout() {
        exercise(|x| {
            x.category(0, 11);
            x.key(PARA);
            assert_eq!(x.ui.page, UiPage::GlobalEqMenu);
            x.key(GLOBAL);
            assert_eq!(x.ui.page, UiPage::Home);
            assert_eq!(x.ui.global_subpage, None);
            x.node.global.startup_view = core150::STARTUP_VIEW_CUSTOM;
            x.mode(4);
            x.key(MODE);
            assert_eq!(x.ui.page, UiPage::CustomMain);
            x.hold(PARA);
            assert_eq!(x.ui.page, UiPage::Home);
            x.key(BACK);
            assert_eq!(x.ui.page, UiPage::CustomMain);
        });
    }

    #[test]
    fn every_model_rendered_in_list_and_rotary_editors() {
        exercise(|x| {
            let mut count = 0;
            x.hold(1 << 4);
            for cat in 0..CATEGORY_COUNT {
                for model in 0..core150::model_count(cat) {
                    let eid = core150::effect_id_for_model(cat, model);
                    x.node.try_set_slot_effect_id(4, eid).unwrap();
                    x.ui.reset_edit();
                    count += 1;
                    for view in [
                        core150::STARTUP_VIEW_RIG_VIEW,
                        core150::STARTUP_VIEW_SIMPLIFIED,
                    ] {
                        x.node.global.startup_view = view;
                        x.capture(
                            UiPage::BlockParams,
                            if view == 1 && cat == 4 && model == 0 {
                                "28-Rotary"
                            } else {
                                ""
                            },
                        );
                        x.key(PARA);
                        x.capture(UiPage::BlockParams, "");
                        x.ui.reset_edit();
                    }
                }
            }
            assert!(count > CATEGORY_COUNT);
        })
    }
}
