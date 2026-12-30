// SPDX-License-Identifier: GPL-3.0-only
//! Native audio insert and GP-180 engine selection.

use super::*;

/// A board-owned native model in a designated NAM slot. Its audio state is
/// borrowed only during this block. The callback receives the effective
/// route (0 both, 1 left, 2 right) after any mono-chain optimizations.
pub struct NativeInsert<'a> {
    pub slot: usize,
    pub process: &'a mut dyn FnMut(&mut [f32], &mut [f32], u8),
}

impl DspEngine {
    /// Assign each serial NAM to A/B by preset slot index, even when bypassed.
    /// Moving icons only changes processing order. A malformed third instance
    /// must never reuse B's weights, ring buffers, smoothing or EQ state.
    #[inline]
    pub(crate) fn nam_instance(&self, slot: usize) -> Option<usize> {
        let is_nam = |i: usize| {
            let id = self.slots[i].effect_id;
            !crate::is_effect_empty(id) && effect_category_from_id(id, i) == 3
        };
        if slot >= BLOCK_COUNT || !is_nam(slot) {
            return None;
        }
        let index = (0..slot).filter(|&i| is_nam(i)).count();
        (index < 2).then_some(index)
    }

    /// Resolve diagnostics to the same engine as the audio callback. A
    /// scene can point away from the resident A engine into its SDRAM cache.
    pub(crate) fn gp180_diag_nam(&self, slot: usize) -> &crate::nam::NamA2LiteEngine {
        if self.nam_instance(slot) == Some(1) {
            #[cfg(target_os = "none")]
            return unsafe { &(*OCRAM_HOT_FX_LINES.0.get()).nam_b };
            #[cfg(not(target_os = "none"))]
            if let Some(lines) = self.hot_lines.inner.as_deref() {
                return &lines.nam_b;
            }
        }
        self.active_nam_ref()
    }

    /// AMP MIX branches A and B share the two serial NAM engines. An
    /// enabled standalone slot has priority over an imported conflicting mix.
    pub(crate) fn serial_nam_busy(&self) -> [bool; 2] {
        let mut busy = [false; 2];
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.enabled
                && let Some(inst) = self.nam_instance(i)
            {
                busy[inst] = true;
            }
        }
        busy
    }
}
