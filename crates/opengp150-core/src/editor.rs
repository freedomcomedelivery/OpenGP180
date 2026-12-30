// SPDX-License-Identifier: GPL-3.0-only
//! Front-panel edits shared by the firmware targets. The caller owns IRQ
//! exclusion, hardware side effects, persistence and any model-switch fades.
use crate::{
    BLOCK_COUNT, CATEGORY_COUNT, CustomLcdLayout, GlobalSettings, effect_category_from_id,
    effect_param_descs,
    fw_node::FwNode,
    is_amp_mix_effect,
    lcd_ui::{self, QuickKnobTarget, UiPage},
};

const SAVE_CHARSET: &[u8] =
    b" ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_+/!.";

pub fn step_save_char(cur: u8, delta: i8) -> u8 {
    let pos = SAVE_CHARSET.iter().position(|&c| c == cur).unwrap_or(0) as i32;
    let next = (pos + delta as i32).rem_euclid(SAVE_CHARSET.len() as i32) as usize;
    SAVE_CHARSET[next]
}

pub fn copy_preset_name_for_edit(src: &[u8]) -> [u8; 16] {
    let mut out = [b' '; 16];
    for i in 0..16.min(src.len()) {
        let c = src[i];
        if c == 0 {
            break;
        }
        out[i] = if SAVE_CHARSET.contains(&c) { c } else { b' ' };
    }
    out
}

pub fn commit_edited_preset_name(src: &[u8; 16], dst: &mut [u8]) {
    let trimmed_len = src
        .iter()
        .rposition(|&c| c != b' ')
        .map(|i| i + 1)
        .unwrap_or(0);
    dst[..16].fill(0);
    if trimmed_len == 0 {
        dst[..16].copy_from_slice(b"OpenGP150 Preset");
    } else {
        dst[..trimmed_len].copy_from_slice(&src[..trimmed_len]);
    }
}

pub fn step_selected_in_order(order: &[u8; BLOCK_COUNT], selected: u8, delta: i8) -> u8 {
    let sel = (selected as usize).min(BLOCK_COUNT - 1) as u8;
    let cur_pos = order
        .iter()
        .position(|&s| (s as usize).min(BLOCK_COUNT - 1) as u8 == sel)
        .unwrap_or(0);
    let next_pos = ((cur_pos as i16 + delta as i16).rem_euclid(BLOCK_COUNT as i16)) as usize;
    (order[next_pos] as usize).min(BLOCK_COUNT - 1) as u8
}

pub fn move_slot_in_order(node: &mut FwNode, slot_idx: usize, delta: i8) {
    if delta == 0 {
        return;
    }
    let target = slot_idx.min(BLOCK_COUNT - 1) as u8;
    let Some(pos) = node
        .dsp
        .order
        .iter()
        .position(|&s| (s as usize).min(BLOCK_COUNT - 1) as u8 == target)
    else {
        return;
    };
    let dest = (pos as i16 + delta as i16).clamp(0, (BLOCK_COUNT - 1) as i16) as usize;
    crate::move_block_in_order(&mut node.dsp.order, pos, dest);
    node.active_preset[0x78..0x84].copy_from_slice(&node.dsp.order);
}

pub fn adjust_block_param(node: &mut FwNode, block_idx: usize, row_idx: usize, delta: i8) {
    let slot = block_idx.min(BLOCK_COUNT - 1);
    let eid = node.dsp.slots[slot].effect_id;
    let cat = effect_category_from_id(eid, slot);
    let descs = effect_param_descs(eid, slot);
    let Some(desc) = descs.get(row_idx) else {
        return;
    };
    let ir_val = node.dsp.slots[slot].params[crate::CAB_IR_SLOT_PARAM_IDX];
    let nam_pwr_val = node.dsp.slots[slot].params[crate::NAM_PWR_AMP_PARAM_IDX];
    if crate::is_cab_param_disabled_for_ir(cat, desc.param_idx, ir_val)
        || crate::is_nam_power_param_disabled(cat, desc.param_idx, nam_pwr_val)
    {
        return;
    }
    let is_model = desc.unit == crate::ParamUnit::ModelIndex
        || desc.param_idx as usize >= crate::MAX_SLOT_PARAMS;
    let p_idx = if is_model {
        crate::MODEL_SELECT_PARAM_IDX
    } else {
        (desc.param_idx as usize).min(crate::MAX_SLOT_PARAMS - 1)
    };
    let cur = if is_model {
        crate::effect_model_from_id(eid, slot) as f32
    } else {
        node.dsp.slots[slot].params[p_idx]
    };
    let next = crate::step_param_value_with_mode(desc, cur, delta, node.global.fine_param_step);
    node.set_slot_param(slot, desc.param_idx as usize, next);
}

pub fn adjust_global_item(node: &mut FwNode, item_idx: usize, delta: i8) -> bool {
    if delta == 0 {
        return false;
    }
    let d = delta as i32;
    let g = &mut node.global;
    match item_idx {
        0 => g.input_level_db = (g.input_level_db as i32 + d).clamp(-20, 20) as i8,
        1 => g.output_vol = (g.output_vol as i32 + d).clamp(0, 100) as u8,
        2 => {
            g.no_cab_left = !g.no_cab_left;
            node.dsp.no_cab_left = g.no_cab_left;
        }
        3 => {
            g.no_cab_right = !g.no_cab_right;
            node.dsp.no_cab_right = g.no_cab_right;
        }
        4 => g.usb_mode = (g.usb_mode as i32 + d).rem_euclid(4) as u8,
        5 => g.usb_audio_vol = (g.usb_audio_vol as i32 + d).clamp(0, 100) as u8,
        6 => g.usb_rec_vol = (g.usb_rec_vol as i32 + d).clamp(0, 100) as u8,
        8 => g.bt_vol = (g.bt_vol as i32 + d).clamp(0, 100) as u8,
        9 => g.midi_channel = (g.midi_channel as i32 + d).rem_euclid(17) as u8,
        10 => g.midi_in_source = (g.midi_in_source as i32 + d).rem_euclid(4) as u8,
        11 => g.midi_cc_profile = u8::from(g.midi_cc_profile == 0),
        12 => g.eq_enabled = !g.eq_enabled,
        14 => {
            g.hp_mode = u8::from(g.hp_mode == 0);
            if g.hp_mode == 0 {
                g.trrs_mic_enabled = false;
            }
        }
        15 => {
            g.usb_charge = (g.usb_charge as i32 + d).rem_euclid(3) as u8;
        }
        16 => g.cpu_mode = (g.cpu_mode as i32 + d).rem_euclid(6) as u8,
        17 => {
            g.lcd_brightness = (g.lcd_brightness as i32 + d * 5).clamp(10, 100) as u8;
        }
        18 => g.footswitch_mode = (g.footswitch_mode as i32 + d).rem_euclid(5) as u8,
        19 => g.midi_tx_feedback = !g.midi_tx_feedback,
        20 => g.midi_clock_sync = !g.midi_clock_sync,
        21 => g.auto_save_preset = !g.auto_save_preset,
        22 => g.fine_param_step = !g.fine_param_step,
        23 => g.main_out_mode = (g.main_out_mode as i32 + d).rem_euclid(3) as u8,
        29 => {
            g.trrs_mic_enabled = !g.trrs_mic_enabled;
            if g.trrs_mic_enabled {
                g.hp_mode = 1; // Mic input requires a TRRS jack.
            }
        }
        30 => {
            let step = if g.fine_param_step { 1 } else { 5 };
            g.trrs_mic_vol = (g.trrs_mic_vol as i32 + d * step).clamp(0, 100) as u8;
        }
        31 => g.trrs_mic_route = (g.trrs_mic_route as i32 + d).rem_euclid(3) as u8,
        32 => {
            // Visual order: Simplified (1) -> Original (0) -> Custom (2); numeric IDs unchanged.
            const ORDER: [u8; 3] = [
                crate::STARTUP_VIEW_SIMPLIFIED,
                crate::STARTUP_VIEW_RIG_VIEW,
                crate::STARTUP_VIEW_CUSTOM,
            ];
            let pos = ORDER.iter().position(|&v| v == g.startup_view).unwrap_or(0);
            g.startup_view = ORDER[(pos as i32 + d).rem_euclid(3) as usize];
        }
        34 => {
            g.fs_ab_hold_mode = u8::from(g.fs_ab_hold_mode == 0);
        }
        _ => return false,
    }
    true
}

pub fn adjust_global_eq_item(node: &mut FwNode, item_idx: usize, delta: i8) -> bool {
    if delta == 0 {
        return false;
    }
    let d = delta as i32;
    let g = &mut node.global;
    let step_freq = |cur: u16| -> u16 {
        let step = ((cur as i32) / 14).max(2);
        (cur as i32 + d * step).clamp(20, 20000) as u16
    };
    match item_idx {
        0 => g.eq_enabled = !g.eq_enabled,
        1 => g.eq_post = !g.eq_post,
        2 => {
            let c = g.eq_low_cut_hz as i32;
            let n = if c == 0 {
                if d > 0 { 80 } else { 0 }
            } else {
                c + d * 10
            };
            g.eq_low_cut_hz = if n < 20 { 0 } else { n.clamp(20, 500) as u16 };
        }
        3 => {
            let c = g.eq_high_cut_hz as i32;
            let n = if c == 0 {
                if d < 0 { 12000 } else { 2000 }
            } else {
                c + d * 500
            };
            g.eq_high_cut_hz = if !(2000..=20000).contains(&n) {
                0
            } else {
                n as u16
            };
        }
        4 => g.eq_band_types ^= 1,
        5 => g.eq_bands[0].freq_hz = step_freq(g.eq_bands[0].freq_hz),
        6 => g.eq_bands[0].gain_db10 = (g.eq_bands[0].gain_db10 as i32 + d).clamp(-120, 120) as i16,
        7 => g.eq_bands[0].q_x10 = (g.eq_bands[0].q_x10 as i32 + d).clamp(3, 100) as u8,
        8 => g.eq_bands[1].freq_hz = step_freq(g.eq_bands[1].freq_hz),
        9 => g.eq_bands[1].gain_db10 = (g.eq_bands[1].gain_db10 as i32 + d).clamp(-120, 120) as i16,
        10 => g.eq_bands[1].q_x10 = (g.eq_bands[1].q_x10 as i32 + d).clamp(3, 100) as u8,
        11 => g.eq_bands[2].freq_hz = step_freq(g.eq_bands[2].freq_hz),
        12 => {
            g.eq_bands[2].gain_db10 = (g.eq_bands[2].gain_db10 as i32 + d).clamp(-120, 120) as i16
        }
        13 => g.eq_bands[2].q_x10 = (g.eq_bands[2].q_x10 as i32 + d).clamp(3, 100) as u8,
        14 => g.eq_band_types ^= 2,
        15 => g.eq_bands[3].freq_hz = step_freq(g.eq_bands[3].freq_hz),
        16 => {
            g.eq_bands[3].gain_db10 = (g.eq_bands[3].gain_db10 as i32 + d).clamp(-120, 120) as i16
        }
        17 => g.eq_bands[3].q_x10 = (g.eq_bands[3].q_x10 as i32 + d).clamp(3, 100) as u8,
        _ => return false,
    }
    true
}

pub fn build_selected_model_label(node: &FwNode, sel: usize) -> [u8; 24] {
    let sel = sel.min(BLOCK_COUNT - 1);
    let sel_eid = node.dsp.slots[sel].effect_id;
    let sel_c = effect_category_from_id(sel_eid, sel);
    let mut model_lbl = [0u8; 24];
    if !crate::is_effect_empty(sel_eid) {
        let src_str: &str = if let Some(ufx_slot) = crate::user_fx_slot_from_id(sel_eid) {
            node.user_fx_slot_display_name(ufx_slot)
        } else if sel_c == 3 {
            let nam_idx = (node.dsp.slots[sel].params[crate::NAM_SLOT_PARAM_IDX]
                .clamp(1.0, crate::NAM_BANK as f32)
                + 0.5) as usize;
            node.nam_slot_display_name(nam_idx)
        } else if sel_c == 6 {
            let cab_idx = (node.dsp.slots[sel].params[crate::CAB_IR_SLOT_PARAM_IDX]
                .clamp(0.0, crate::CAB_IR_BANK as f32)
                + 0.5) as usize;
            node.cab_slot_display_name(cab_idx)
        } else if is_amp_mix_effect(sel_eid, sel) {
            let max_amix = (7 + crate::NAM_BANK) as f32;
            let a_idx = (node.dsp.slots[sel].params[0].clamp(0.0, max_amix) + 0.5) as usize;
            let b_idx = (node.dsp.slots[sel].params[6].clamp(0.0, max_amix) + 0.5) as usize;
            let name_a = if a_idx >= 8 {
                node.nam_slot_display_name(a_idx - 7)
            } else {
                crate::model_name(4, a_idx).1
            };
            let name_b = if b_idx >= 8 {
                node.nam_slot_display_name(b_idx - 7)
            } else {
                crate::model_name(4, b_idx).1
            };
            let sa = name_a.as_bytes();
            let sb = name_b.as_bytes();
            let ta = sa.len().min(10);
            model_lbl[..ta].copy_from_slice(&sa[..ta]);
            if ta + 2 < model_lbl.len() {
                model_lbl[ta] = b'+';
                let tb = sb.len().min(model_lbl.len() - ta - 1);
                model_lbl[ta + 1..ta + 1 + tb].copy_from_slice(&sb[..tb]);
            }
            ""
        } else {
            let mi = crate::effect_model_from_id(sel_eid, sel);
            crate::model_name(sel_c, mi).1
        };
        let sb = src_str.as_bytes();
        let cp = sb.len().min(model_lbl.len());
        model_lbl[..cp].copy_from_slice(&sb[..cp]);
    }
    model_lbl
}

pub fn page_for_fs_mode(mode: u8, startup: u8) -> UiPage {
    match mode {
        1 => UiPage::StompGig,
        4 => UiPage::SetlistDeck,
        _ if startup == crate::STARTUP_VIEW_CUSTOM => UiPage::CustomMain,
        _ => UiPage::Home,
    }
}

pub fn quick_targets(page: UiPage, g: &GlobalSettings, lcd: &CustomLcdLayout) -> [u8; 3] {
    match page {
        UiPage::CustomMain => lcd.knob_targets,
        UiPage::StompGig
            if g.startup_view == crate::STARTUP_VIEW_CUSTOM && lcd.screen_enabled() =>
        {
            lcd.knob_targets
        }
        UiPage::StompGig => g.fssd_quick_knobs,
        _ => g.home_quick_knobs,
    }
}

/// Move through enabled categories, including the empty position. The node
/// enforces resource limits for the active target. Power and bypass changes
/// remain with the caller to allow a board to mirror them into a second UI.
pub fn step_slot_effect(node: &mut FwNode, slot: usize, delta: i8) -> bool {
    if slot >= BLOCK_COUNT || delta == 0 {
        return false;
    }
    let id = node.dsp.slots[slot].effect_id;
    let current = if crate::is_effect_empty(id) {
        CATEGORY_COUNT
    } else {
        effect_category_from_id(id, slot)
    };
    let count = (CATEGORY_COUNT + 1) as i16;
    let mut next = (current as i16 + delta as i16).rem_euclid(count);
    for _ in 0..count {
        let eid = if next as usize == CATEGORY_COUNT {
            crate::EFFECT_ID_EMPTY
        } else {
            crate::default_effect_id_for_category(next as usize)
        };
        if node.can_set_slot_effect(slot, eid) {
            node.set_slot_effect_id(slot, eid);
            return true;
        }
        next = (next + delta.signum() as i16).rem_euclid(count);
    }
    false
}

pub fn step_slot_route(node: &mut FwNode, slot: usize, delta: i8) {
    if slot >= BLOCK_COUNT
        || delta == 0
        || effect_category_from_id(node.dsp.slots[slot].effect_id, slot) == crate::CAT_USB_FX_LOOP
    {
        return;
    }
    let route = (node.dsp.routes[slot].min(2) as i16 + delta as i16).rem_euclid(3) as u8;
    node.set_slot_route(slot, route);
}

/// The quick knob menu uses three assignments per screen, then a reset
/// command per screen. Return the storage area that needs to be updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnobStorage {
    Global,
    Custom,
}

fn knob_group(node: &mut FwNode, group: usize) -> Option<(&mut [u8; 3], KnobStorage)> {
    match group {
        0 => Some((&mut node.global.home_quick_knobs, KnobStorage::Global)),
        1 => Some((&mut node.global.fssd_quick_knobs, KnobStorage::Global)),
        2 => Some((&mut node.custom_lcd.knob_targets, KnobStorage::Custom)),
        _ => None,
    }
}

pub fn step_quick_knob(node: &mut FwNode, row: usize, delta: i8) -> Option<KnobStorage> {
    if delta == 0 || row >= 9 {
        return None;
    }
    let ids = core::array::from_fn(|i| node.dsp.slots[i].effect_id);
    let (knobs, storage) = knob_group(node, row / 3)?;
    let knob = &mut knobs[row % 3];
    *knob = lcd_ui::step_valid_quick_knob_target(*knob, delta, &ids);
    Some(storage)
}

pub fn reset_quick_knob(node: &mut FwNode, row: usize) -> Option<KnobStorage> {
    let (knobs, storage) = knob_group(node, row.checked_sub(9)?)?;
    *knobs = if row == 9 {
        crate::DEFAULT_HOME_QUICK_KNOBS
    } else {
        crate::DEFAULT_FSSD_QUICK_KNOBS
    };
    Some(storage)
}

/// Apply the global part of a quick knob turn. Return a resolved slot edit
/// to the caller so it can prepare the audio path before changing assets.
pub fn turn_quick_knob(
    node: &mut FwNode,
    target: u8,
    selected: usize,
    delta: i8,
    max_bpm: u16,
) -> QuickKnobTarget {
    let ids = core::array::from_fn(|i| node.dsp.slots[i].effect_id);
    let resolved = lcd_ui::resolve_quick_knob_target(target, &ids, selected.min(BLOCK_COUNT - 1));
    match resolved {
        QuickKnobTarget::InputDb => {
            adjust_global_item(node, 0, delta);
        }
        QuickKnobTarget::OutputVol => {
            adjust_global_item(node, 1, delta);
        }
        QuickKnobTarget::Bpm => {
            let max = max_bpm.clamp(40, 250) as i16;
            let bpm = node.dsp.tempo_bpm.clamp(40, max as u16) as i16;
            node.sync_bpm_to_delays((bpm + delta as i16).clamp(40, max) as u16);
        }
        _ => {}
    }
    resolved
}

/// Capture just the information required to interpret an encoder event.
/// No references to the DSP escape the board's critical section.
#[derive(Clone, Copy)]
pub struct BlockEditor {
    slot: usize,
    id: u32,
    view: u8,
    ir: f32,
    power: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParaTurn {
    Cursor(u8),
    Page(u8),
    Edit {
        row: usize,
        step: i8,
        keep_page: bool,
    },
}

impl BlockEditor {
    pub fn read(node: &FwNode, slot: usize) -> Self {
        let slot = slot.min(BLOCK_COUNT - 1);
        let fx = &node.dsp.slots[slot];
        Self {
            slot,
            id: fx.effect_id,
            view: node.global.startup_view,
            ir: fx.params[crate::CAB_IR_SLOT_PARAM_IDX],
            power: fx.params[crate::NAM_PWR_AMP_PARAM_IDX],
        }
    }

    pub fn effect_id(&self) -> u32 {
        self.id
    }

    pub fn rotary(&self) -> bool {
        crate::is_rotary_block_edit(self.view, self.id, self.slot)
    }

    /// PARA press advances one page. Without a selector, turning it also pages.
    pub fn step_page(&self, cursor: u8, delta: i8) -> u8 {
        let pages = effect_param_descs(self.id, self.slot)
            .len()
            .div_ceil(3)
            .max(1);
        ((cursor as i16 / 3 + delta as i16).rem_euclid(pages as i16) * 3) as u8
    }

    pub fn retained_page(&self, cursor: u8, new_id: u32) -> u8 {
        let count = effect_param_descs(new_id, self.slot).len();
        (cursor / 3).min((count.saturating_sub(1) / 3) as u8) * 3
    }

    pub fn turn(&self, cursor: u8, editing: bool, delta: i8) -> ParaTurn {
        self.turn_with_steps(cursor, editing, delta, delta.signum())
    }

    /// Hardware encoders select one model per poll. A simulator can batch
    /// several detents into one event while stepping a list by a single row.
    pub fn turn_with_steps(
        &self,
        cursor: u8,
        editing: bool,
        delta: i8,
        rotary_steps: i8,
    ) -> ParaTurn {
        if self.rotary() {
            return if let Some(row) = crate::block_para_model_desc_index(self.id, self.slot) {
                ParaTurn::Edit {
                    row,
                    step: rotary_steps,
                    keep_page: true,
                }
            } else {
                ParaTurn::Page(self.step_page(cursor, rotary_steps))
            };
        }
        if editing {
            return ParaTurn::Edit {
                row: cursor as usize,
                step: delta,
                keep_page: false,
            };
        }
        let rows = effect_param_descs(self.id, self.slot);
        let category = effect_category_from_id(self.id, self.slot);
        let mut next = cursor;
        for _ in 0..delta.unsigned_abs() {
            for _ in 0..rows.len() {
                next = (next as i16 + delta.signum() as i16).rem_euclid(rows.len() as i16) as u8;
                let idx = rows[next as usize].param_idx;
                if !crate::is_cab_param_disabled_for_ir(category, idx, self.ir)
                    && !crate::is_nam_power_param_disabled(category, idx, self.power)
                {
                    break;
                }
            }
        }
        ParaTurn::Cursor(next)
    }

    /// Match the number of rows left below plots and the dynamics meter.
    pub fn first_knob_row(&self, cursor: u8, scroll: u8, dynamics_meter: bool) -> usize {
        let cat = effect_category_from_id(self.id, self.slot);
        let eq = crate::EqModel::from_usize(crate::effect_model_from_id(self.id, self.slot));
        let count = effect_param_descs(self.id, self.slot).len();
        let short = (cat == crate::CAT_EQ
            && matches!(
                eq,
                crate::EqModel::Gtr7Band | crate::EqModel::Bass7Band | crate::EqModel::Para5Band
            ))
            || (cat == 6 && self.ir < 0.5);
        if self.rotary() {
            cursor as usize / 3 * 3
        } else if short {
            (cursor as usize)
                .saturating_sub(2)
                .min(count.saturating_sub(3))
        } else if dynamics_meter && crate::is_dynamics_effect(self.id, self.slot) {
            (cursor as usize).saturating_sub(3)
        } else {
            (scroll as usize).min(count.saturating_sub(5))
        }
    }
}

/// Zero-based drum menu rows assigned to the three physical knobs.
pub const DRUM_KNOB_ROWS: [u8; 3] = [1, 2, 4];

pub fn turn_drum(node: &mut FwNode, row: u8, delta: i8) {
    if delta == 0 {
        return;
    }
    let d = delta as i32;
    match row {
        0 => node.drum.enabled = !node.drum.enabled,
        1 => {
            node.drum.style =
                (node.drum.style as i32 + d).rem_euclid(crate::drums::DRUM_STYLE_COUNT as i32) as u8
        }
        2 => node.set_drum_bpm((node.drum.bpm as i32 + d).clamp(40, 250) as u16),
        3 => {
            node.drum.subdivision = (node.drum.subdivision as i32 + d)
                .rem_euclid(crate::drums::DRUM_SUBDIV_COUNT as i32)
                as u8
        }
        4 => node.drum.volume = (node.drum.volume as i32 + d).clamp(0, 100) as u8,
        5 => node.set_drum_sync(!node.drum.sync),
        _ => {}
    }
}

pub fn turn_looper(node: &mut FwNode, knob: usize, delta: i8) {
    if delta == 0 {
        return;
    }
    match knob {
        0 => node.looper.post_fx = !node.looper.post_fx,
        1 => {
            node.looper.level_pct =
                (node.looper.level_pct as i16 + delta as i16).clamp(0, 100) as u8
        }
        2 => {
            node.looper.feedback_pct =
                (node.looper.feedback_pct as i16 + delta as i16).clamp(0, 100) as u8
        }
        _ => {}
    }
}

/// Return true for global input trim, which the board may need to persist.
pub fn turn_tuner(node: &mut FwNode, page: u8, knob: usize, delta: i8) -> bool {
    if delta == 0 {
        return false;
    }
    let d = delta as i32;
    let t = &mut node.tuner;
    match (page & 1, knob) {
        (0, 0) => t.input_src = u8::from(t.input_src == 0),
        (0, 1) => t.a4_hz = (t.a4_hz as i32 + d).clamp(430, 450) as u16,
        (0, 2) => t.offset_cents = (t.offset_cents as i32 + d).clamp(-50, 50) as i8,
        (1, 0) => t.mode = (t.mode as i32 + d).rem_euclid(3) as u8,
        (1, 1) => t.flat_semitones = (t.flat_semitones as i32 + d).clamp(0, 4) as u8,
        (1, 2) => return adjust_global_item(node, 0, delta),
        _ => {}
    }
    false
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    extern crate std;
    use super::*;

    // The host node includes the preset banks that normally live in SDRAM.
    fn with_node(check: fn(&mut FwNode)) {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(move || {
                let mut node = FwNode::new();
                node.init_defaults();
                check(&mut node);
                #[cfg(feature = "gp180-board")]
                {
                    node.init_defaults_for_device(crate::Device::Gp180);
                    check(&mut node);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn reorder_keeps_slot_identity_and_updates_preset() {
        with_node(|n| {
            n.dsp.order = core::array::from_fn(|i| i as u8);
            move_slot_in_order(n, 2, 3);
            assert_eq!(&n.dsp.order[..6], &[0, 1, 3, 4, 5, 2]);
            assert_eq!(&n.active_preset[0x78..0x84], &n.dsp.order);
            assert_eq!(step_selected_in_order(&n.dsp.order, 5, 1), 2);
            assert_eq!(step_selected_in_order(&n.dsp.order, 0, -1), 11);
            move_slot_in_order(n, 2, i8::MIN);
            assert_eq!(n.dsp.order[0], 2);
        });
    }

    #[test]
    fn rotary_page_and_model_selection_follow_the_current_effect() {
        with_node(|n| {
            n.global.startup_view = crate::STARTUP_VIEW_SIMPLIFIED;
            n.set_slot_effect_id(4, crate::effect_id_for_model(4, 0));
            let block = BlockEditor::read(n, 4);
            let row = crate::block_para_model_desc_index(block.effect_id(), 4).unwrap();
            assert_eq!(
                block.turn(4, false, 4),
                ParaTurn::Edit {
                    row,
                    step: 1,
                    keep_page: true
                }
            );
            assert_eq!(block.first_knob_row(4, 0, false), 3);
            assert_eq!(block.step_page(3, -1), 0);
            adjust_block_param(n, 4, row, 1);
            let next = n.dsp.slots[4].effect_id;
            assert_eq!(crate::effect_model_from_id(next, 4), 1);
            assert_eq!(block.retained_page(4, next), 3);
            assert_eq!(block.retained_page(12, crate::EFFECT_ID_EMPTY), 0);
        });
    }

    #[test]
    fn global_and_custom_bindings_use_separate_save_targets() {
        with_node(|n| {
            assert_eq!(step_quick_knob(n, 0, 1), Some(KnobStorage::Global));
            let home = n.global.home_quick_knobs;
            assert_ne!(home, crate::DEFAULT_HOME_QUICK_KNOBS);
            assert_eq!(step_quick_knob(n, 6, 1), Some(KnobStorage::Custom));
            assert_eq!(reset_quick_knob(n, 11), Some(KnobStorage::Custom));
            assert_eq!(n.custom_lcd.knob_targets, crate::DEFAULT_FSSD_QUICK_KNOBS);
            assert_eq!(n.global.home_quick_knobs, home);
            assert_eq!(reset_quick_knob(n, 9), Some(KnobStorage::Global));
            assert_eq!(n.global.home_quick_knobs, crate::DEFAULT_HOME_QUICK_KNOBS);
            assert_eq!(reset_quick_knob(n, 8), None);
            assert_eq!(step_quick_knob(n, 9, 1), None);
            turn_quick_knob(n, crate::QK_PVOL, 4, 127, 240);
            assert_eq!(n.global.output_vol, 100);
            n.dsp.tempo_bpm = 235;
            turn_quick_knob(n, crate::QK_BPM, 4, 20, 240);
            assert_eq!((n.dsp.tempo_bpm, n.drum.bpm), (240, 240));
            turn_quick_knob(n, crate::QK_BPM, 4, 20, 250);
            assert_eq!((n.dsp.tempo_bpm, n.drum.bpm), (250, 250));
        });
    }

    #[test]
    fn global_eq_tuner_drum_and_looper_limits() {
        with_node(|n| {
            assert!(!adjust_global_item(n, 7, 1));
            assert!(!adjust_global_item(n, 14, 0));
            n.global.trrs_mic_enabled = false;
            assert!(adjust_global_item(n, 29, 1));
            assert_eq!(n.global.hp_mode, 1);
            assert!(adjust_global_item(n, 14, 1));
            assert!(!n.global.trrs_mic_enabled);
            n.global.eq_low_cut_hz = 0;
            assert!(adjust_global_eq_item(n, 2, 1));
            assert_eq!(n.global.eq_low_cut_hz, 80);
            assert!(adjust_global_eq_item(n, 2, -7));
            assert_eq!(n.global.eq_low_cut_hz, 0);
            assert!(!turn_tuner(n, 0, 1, 127));
            assert_eq!(n.tuner.a4_hz, 450);
            assert!(turn_tuner(n, 1, 2, -127));
            assert_eq!(n.global.input_level_db, -20);
            n.drum.style = 0;
            turn_drum(n, 1, -1);
            assert_eq!(n.drum.style, crate::drums::DRUM_STYLE_COUNT - 1);
            turn_looper(n, 1, -127);
            turn_looper(n, 2, 127);
            assert_eq!((n.looper.level_pct, n.looper.feedback_pct), (0, 100));
        });
    }
}
