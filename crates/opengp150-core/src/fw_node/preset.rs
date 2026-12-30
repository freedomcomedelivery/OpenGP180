// SPDX-License-Identifier: GPL-3.0-only
//! Shared preset codec and bank cache. A program contains the base graph
//! and the scene overrides. The wire header is selected by the transport.
use super::*;

/// The same graph can travel in a bank message or a standalone preset body.
pub enum PresetHeader {
    Bank(u16),
    Standalone,
}

/// In-place writer for the current schema. Avoid a second preset on the stack.
pub struct PresetWriter<'a>(&'a mut [u8; PRESET_LEN]);

impl<'a> PresetWriter<'a> {
    pub fn new(
        out: &'a mut [u8; PRESET_LEN],
        device_id: u16,
        header: PresetHeader,
        name: &[u8],
        tempo: u16,
        order: &[u8; BLOCK_COUNT],
    ) -> Self {
        out.fill(0);
        match header {
            PresetHeader::Bank(slot) => {
                out[..2].copy_from_slice(&0x3011u16.to_le_bytes());
                out[4..6].copy_from_slice(&slot.to_le_bytes());
                out[8..10].copy_from_slice(&0x3010u16.to_le_bytes());
            }
            PresetHeader::Standalone => {
                out[2..4].copy_from_slice(&((PRESET_LEN - 4) as u16).to_le_bytes());
                out[10..12].copy_from_slice(&((PRESET_LEN - 16) as u16).to_le_bytes());
            }
        }
        out[12..14].copy_from_slice(&device_id.to_le_bytes());
        out[PRESET_SCHEMA_OFFSET..PRESET_SCHEMA_OFFSET + 2]
            .copy_from_slice(&PRESET_SCHEMA_V9.to_le_bytes());
        out[PRESET_BPM_OFFSET..PRESET_BPM_OFFSET + 2].copy_from_slice(&tempo.to_le_bytes());
        let len = name.len().min(16);
        out[0x2c..0x2c + len].copy_from_slice(&name[..len]);
        out[0x78..0x84].copy_from_slice(order);
        Self(out)
    }

    pub fn block(
        &mut self,
        index: usize,
        enabled: bool,
        effect_id: u32,
        route: u8,
        params: &[f32; MAX_SLOT_PARAMS],
    ) {
        assert!(index < BLOCK_COUNT);
        self.0[0x6c + index] = route.min(2);
        let base = 0x84 + index * 0x44;
        self.0[base] = u8::from(enabled);
        self.0[base + 4..base + 8].copy_from_slice(&effect_id.to_le_bytes());
        for (p, value) in params.iter().enumerate() {
            let offset = preset_param_offset(index, p);
            self.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// Snapshot of the editable sound, excluding global and transport settings.
#[derive(Clone, Copy)]
pub struct PresetSnapshot {
    pub raw: [u8; PRESET_LEN],
    pub scenes: PresetScenes,
}

impl PresetSnapshot {
    /// Install a saved graph and its overrides together in the working bank.
    pub fn stage(&self, node: &mut FwNode, slot: u16) {
        let i = normalize_preset_slot(slot) as usize;
        node.bank_presets_mut()[i] = self.raw;
        node.bank_scenes_mut()[i] = self.scenes;
    }

    /// Check scene-only edits as well as edits to the base graph.
    pub fn matches(&self, node: &FwNode) -> bool {
        self.raw == node.active_preset && self.scenes == node.active_scenes
    }
}

impl FwNode {
    #[inline]
    pub fn preset_snapshot(&self) -> PresetSnapshot {
        PresetSnapshot {
            raw: self.active_preset,
            scenes: self.active_scenes,
        }
    }

    /// Stage volatile edits without committing to NOR or rewriting the
    /// transport header. Full bank saves also store MIDI and control maps.
    #[inline]
    pub fn cache_active_sound(&mut self) {
        self.preset_snapshot().stage(self, self.active_slot);
    }

    /// Restore a working sound after an external bank/slot selection. Leave
    /// delay/reverb history and controller bindings owned by the live panel.
    pub fn recall_working_sound(&mut self, slot: u16) {
        self.invalidate_scene_nam_cache();
        self.activate_cached_sound(normalize_preset_slot(slot), false);
    }

    /// Use the exact same order for bank changes and panel recalls. The base
    /// graph must be bound before applying active scene overrides.
    pub(super) fn activate_cached_sound(&mut self, slot: u16, bank_switch: bool) {
        let i = slot as usize;
        self.active_slot = slot;
        self.active_preset = self.bank_presets_ref()[i];
        self.active_scenes = self.bank_scenes_ref()[i];
        if bank_switch {
            self.active_preset[4..6].copy_from_slice(&slot.to_le_bytes());
            self.dsp.clear_fx_states();
        } else {
            self.dsp.clear_param_smoothers();
        }
        self.sync_dsp_from_active();
        if self.active_scenes.active_scene != 0 {
            self.select_scene(self.active_scenes.active_scene);
        }
        if bank_switch {
            if !self.defer_nam_prewarm
                && self.dsp.preset_uses_nam()
                && self.dsp.nam.loaded
                && !self.dsp.nam.prewarmed
            {
                self.dsp.nam.prewarm_a2_lite();
            }
            self.dsp.ensure_ir_partitions_ready();
        }
        self.mark_preset_saved();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_envelopes_keep_the_v9_layout_including_extended_parameters() {
        let order = [0, 1, 2, 3, 10, 4, 5, 6, 7, 8, 9, 11];
        for (header, id, prefix) in [
            (
                PresetHeader::Bank(9),
                0x1500,
                [0x11, 0x30, 0, 0, 9, 0, 0, 0, 0x10, 0x30, 0, 0],
            ),
            (
                PresetHeader::Standalone,
                0x1800,
                [0, 0, 0x64, 4, 0, 0, 0, 0, 0, 0, 0x58, 4],
            ),
        ] {
            let mut actual = [0xff; PRESET_LEN];
            let mut expected = [0; PRESET_LEN];
            let mut writer = PresetWriter::new(&mut actual, id, header, b"1A CLEAN  ", 101, &order);
            expected[..12].copy_from_slice(&prefix);
            expected[12..14].copy_from_slice(&id.to_le_bytes());
            expected[0x2c..0x36].copy_from_slice(b"1A CLEAN  ");
            expected[0x3c..0x40].copy_from_slice(&[9, 0, 101, 0]);
            expected[0x78..0x84].copy_from_slice(&order);
            for slot in 0..12 {
                let params = core::array::from_fn(|p| (slot * 100 + p) as f32);
                let eid = effect_id_for_model(slot, 0);
                let route = slot as u8 % 4;
                writer.block(slot, slot % 2 != 0, eid, route, &params);
                expected[0x6c + slot] = route.min(2);
                let base = 0x84 + 0x44 * slot;
                expected[base] = (slot % 2) as u8;
                expected[base + 4..base + 8].copy_from_slice(&eid.to_le_bytes());
                for (p, v) in params.iter().enumerate() {
                    let offset = if p < 15 {
                        base + 8 + p * 4
                    } else {
                        0x3b4 + 12 * slot + 4 * (p - 15)
                    };
                    expected[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            assert_eq!(actual, expected);
        }
    }

    // Continuous parameters glide towards their scene target over several
    // audio blocks, including when the active scene is restored at startup.
    fn settle(node: &mut FwNode) {
        for _ in 0..64 {
            node.dsp
                .process_stereo_block(&mut [0.0; 64], &mut [0.0; 64]);
        }
    }

    fn exercise_cache(node: &mut FwNode, panel: bool) {
        let id = effect_id_for_model(4, 1);
        node.set_slot_effect_id(4, id);
        node.set_slot_route(4, 2);
        node.set_slot_param(4, 0, 22.0);
        if panel {
            // Standalone records do not carry a bank slot in the header.
            node.active_preset[4..6].fill(0);
        }
        for scene in 1..=3 {
            node.select_scene(scene);
            settle(node);
            let before = node.preset_snapshot();
            node.set_slot_param(4, 0, scene as f32 * 10.0);
            assert_eq!(node.active_preset, before.raw);
            assert!(!before.matches(node));
            node.set_slot_power(4, scene != 2);
        }
        if panel {
            node.cache_active_sound();
        } else {
            node.save_active_to_bank();
        }
        let saved = node.preset_snapshot();
        let mut wire = [0; PresetScenes::WIRE_LEN];
        saved.scenes.encode(&mut wire);
        let restored = PresetSnapshot {
            raw: saved.raw,
            scenes: PresetScenes::decode(&wire).unwrap(),
        };
        restored.stage(node, 9);
        node.switch_preset(2);
        if panel {
            node.recall_working_sound(9);
            assert_eq!(&node.active_preset[4..6], &[0, 0]);
        } else {
            node.switch_preset(9);
            assert_eq!(&node.active_preset[4..6], &[9, 0]);
        }
        assert_eq!(node.active_slot, 9);
        assert_eq!(node.active_scenes, saved.scenes);
        assert_eq!(node.active_scenes.active_scene, 3);
        assert_eq!(node.dsp.param_target(4, 0), 30.0);
        settle(node);
        assert_eq!(node.dsp.slots[4].params[0], 30.0);
        assert_eq!(node.dsp.routes[4], 2);
        for scene in 1..=3 {
            node.select_scene(scene);
            settle(node);
            assert_eq!(node.dsp.slots[4].enabled, scene != 2);
            assert_eq!(node.dsp.slots[4].params[0], scene as f32 * 10.0);
        }
        node.select_scene(0);
        settle(node);
        assert_eq!(node.dsp.slots[4].params[0], 22.0);

        // A queued ramp from the departing sound cannot leak into the next.
        node.cache_active_sound();
        node.switch_preset(2);
        node.set_slot_effect_id(4, id);
        node.set_slot_power(4, true);
        node.dsp.queue_midi_smooth_param(4, 0, 89.0, false);
        assert_eq!(node.dsp.param_target(4, 0), 89.0);
        if panel {
            node.recall_working_sound(9);
        } else {
            node.switch_preset(9);
        }
        settle(node);
        assert_eq!(node.dsp.slots[4].params[0], 22.0);
    }

    #[test]
    fn bank_recall_preserves_all_four_scenes() {
        let mut node = FwNode::new();
        node.init_defaults();
        exercise_cache(&mut node, false);
    }

    #[cfg(feature = "gp180-board")]
    #[test]
    fn panel_recall_preserves_all_four_scenes() {
        let mut node = FwNode::new();
        node.init_defaults_for_device(crate::Device::Gp180);
        exercise_cache(&mut node, true);
    }
}
