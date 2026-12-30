// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 boot setup and front-panel edits. Reject a conflicting assignment
//! before modifying a live preset or resetting an effect's DSP state.

use super::*;
use crate::Device;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainEditError {
    InvalidSlot,
    Empty,
    DuplicateUsbLoop,
    NamLimit,
    NamInUse,
}

impl FwNode {
    pub const fn new_for_device(device: Device) -> Self {
        let mut node = Self::new();
        node.device = device;
        node
    }

    pub fn device(&self) -> Device {
        self.device
    }

    /// Initialize a statically allocated, zero-filled node in place.
    pub fn init_defaults_for_device(&mut self, device: Device) {
        self.device = device;
        self.init_defaults();
    }

    /// Process the board-owned SnapTone in place, through the same pre/post
    /// looper, tuner, EQ and meters as the regular stereo service.
    #[inline]
    pub fn service_stereo_audio_block_with_insert(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        usb_loop: Option<&mut crate::dsp::UsbFxLoopBlock<'_>>,
        native: Option<crate::dsp::NativeInsert<'_>>,
    ) {
        self.service_stereo_audio_block_inner(left, right, usb_loop, native);
    }

    /// The dedicated GP-180 SNAP key uses the board-owned flash model.
    /// Its dormant NAM selector must never load a Suite capture.
    pub(super) fn gp180_native_nam(&self, slot: usize) -> bool {
        self.device == Device::Gp180
            && slot == crate::midi::d5::SNAP as usize
            && self.builtin_category(self.dsp.slots[slot].effect_id, slot) == 3
    }

    pub(super) fn gp180_user_fx_defaults(&self, id: u32, params: &mut [f32; MAX_SLOT_PARAMS]) {
        params.fill(0.0);
        if let Some(slot) = crate::user_fx_slot_from_id(id)
            && let Some(bank) = self.dsp.user_fx_bank_ref()
            && bank.slots[slot].occupied
        {
            let header = &bank.slots[slot].header;
            for (value, desc) in params
                .iter_mut()
                .zip(&header.params)
                .take(header.param_count as usize)
            {
                *value = desc.default;
            }
        }
    }

    /// Keep an unknown positive reference intact. Clamping it to the last
    /// bank slot would play a different profile.
    pub(super) fn bind_gp180_nam(&mut self, i: usize, slots: &mut [Option<usize>; 2]) {
        let Some(instance) = self.dsp.nam_instance(i) else {
            return;
        };
        let raw = &mut self.dsp.slots[i].params[NAM_SLOT_PARAM_IDX];
        if !raw.is_finite() || *raw < 1.0 {
            *raw = 1.0;
            let off = preset_param_offset(i, NAM_SLOT_PARAM_IDX);
            self.active_preset[off..off + 4].copy_from_slice(&raw.to_le_bytes());
        }
        let bank = (*raw + 0.5) as usize;
        if !self.gp180_native_nam(i) {
            slots[instance] = Some(bank);
        }
    }

    pub(super) fn check_slot_effect(
        &self,
        slot_idx: usize,
        effect_id: u32,
    ) -> Result<(), ChainEditError> {
        if slot_idx >= BLOCK_COUNT {
            return Err(ChainEditError::InvalidSlot);
        }
        if crate::is_effect_empty(effect_id) {
            return Ok(());
        }
        let cat = effect_category_from_id(effect_id, slot_idx);
        let (max, error) = match cat {
            3 => (2, ChainEditError::NamLimit),
            crate::CAT_USB_FX_LOOP => (1, ChainEditError::DuplicateUsbLoop),
            _ => return Ok(()),
        };
        let used = self
            .dsp
            .slots
            .iter()
            .enumerate()
            .filter(|&(slot, fx)| {
                slot != slot_idx
                    && !crate::is_effect_empty(fx.effect_id)
                    && effect_category_from_id(fx.effect_id, slot) == cat
            })
            .count();
        if used >= max { Err(error) } else { Ok(()) }
    }

    pub fn try_set_slot_effect_id(
        &mut self,
        slot: usize,
        effect_id: u32,
    ) -> Result<(), ChainEditError> {
        self.check_slot_effect(slot, effect_id)?;
        self.apply_slot_effect(slot, effect_id);
        Ok(())
    }

    pub fn try_set_slot_power(&mut self, slot: usize, enabled: bool) -> Result<(), ChainEditError> {
        let block = self
            .dsp
            .slots
            .get(slot)
            .ok_or(ChainEditError::InvalidSlot)?;
        if enabled && !block.enabled {
            if crate::is_effect_empty(block.effect_id) {
                return Err(ChainEditError::Empty);
            }
            self.check_slot_effect(slot, block.effect_id)?;
            let cat = effect_category_from_id(block.effect_id, slot);
            if cat == crate::CAT_AMP_MIX {
                let [a, b] = self.dsp.serial_nam_busy();
                if (a && block.params[0] >= 7.5) || (b && block.params[6] >= 7.5) {
                    return Err(ChainEditError::NamInUse);
                }
            } else if let Some(inst) = self.dsp.nam_instance(slot) {
                if self.dsp.slots.iter().enumerate().any(|(i, mix)| {
                    mix.enabled
                        && crate::is_amp_mix_effect(mix.effect_id, i)
                        && mix.params[inst * 6] >= 7.5
                }) {
                    return Err(ChainEditError::NamInUse);
                }
            }
        }
        self.set_slot_power(slot, enabled);
        Ok(())
    }
}

impl FwNode {
    /// Invalidate one zero-based library entry without changing the preset.
    /// A bulk restore can replace or erase several entries before rebinding.
    pub fn gp180_forget_asset(&mut self, nam: bool, slot: usize) {
        if nam {
            if slot >= NAM_BANK {
                return;
            }
            self.nam_bank_ok[slot] = false;
            self.nam_slots_mut()[slot] = LibSlotMeta::empty();
            self.nam_long_names_mut()[slot].fill(0);
            self.nam_bank_mut()[slot].fill(0);
            self.loaded_nam_slot = None;
            self.loaded_nam_b_slot = None;
            self.invalidate_scene_nam_cache();
        } else {
            if slot >= CAB_IR_BANK {
                return;
            }
            self.cab_ir_len[slot] = 0;
            self.cab_ir_stereo[slot] = false;
            self.cab_slots_mut()[slot] = LibSlotMeta::empty();
            self.cab_long_names_mut()[slot].fill(0);
            self.cab_ir_bank_mut()[slot].fill(0);
            self.cab_ir_bank_r_mut()[slot].fill(0);
            if self.cab_nam_slot == Some(slot) {
                self.cab_nam_slot = None;
                self.dsp.cab_is_nam = false;
            }
            self.loaded_cab_slot = None;
        }
    }

    /// Reapply the active preset's references after a verified library change.
    /// Replacing an item in-place must not reuse the old weights or IR partitions.
    /// Run only in the foreground with SAI interrupts enabled.
    #[inline(never)]
    pub fn gp180_library_changed(&mut self) {
        self.loaded_cab_slot = None;
        self.loaded_nam_slot = None;
        self.select_nam_b_model(0);
        self.invalidate_scene_nam_cache();
        self.pending_scene_asset_sync = true;
        self.gp180_service_assets();
    }

    /// Finish deferred scene edits and prepare convolution and NAM history
    /// before the next audio block, without doing work in the DMA handler.
    #[inline(never)]
    pub fn gp180_service_assets(&mut self) {
        if core::mem::take(&mut self.pending_scene_asset_sync) {
            self.sync_active_nam_and_cab_assets();
        }
        self.dsp.ensure_ir_partitions_ready();
        self.dsp.cab_nam_prewarm_if_needed();
        if self.loaded_nam_slot.is_some() {
            warm(&mut self.dsp.nam);
        }
        if self.loaded_nam_b_slot.is_some() {
            warm(self.dsp.nam_b_mut());
        }
    }
}

fn warm(engine: &mut crate::nam::NamA2LiteEngine) {
    if !engine.loaded || engine.prewarmed {
        return;
    }
    if engine.is_a2_lite {
        engine.prewarm_a2_lite_instant();
    } else {
        engine.begin_async_prewarm(0.0, 0.0);
        while !engine.step_async_prewarm(256) {}
    }
}

#[cfg(test)]
mod tests;
