// SPDX-License-Identifier: GPL-3.0-only
//! GP-150 OGP1 sector format (flexspi::save_preset_with_midi_and_scenes_to_flash).
//! Keep the two GP-180 copies and publish through its existing root only after
//! readback. Board data lives in the unused gap after the 1128 byte V9 graph.
use super::*;
use crate::{SETLIST_COUNT, Setlist};

const RAW: usize = 256;
const CTRL: usize = RAW + 2048;
const MAP: usize = CTRL + 512;
const SCENES: usize = MAP + 512;
const META: usize = 1536;
const GLOB: usize = META + 8;
const D5: usize = GLOB + GlobalSettings::WIRE_LEN;
const LIST: usize = Setlist::FLASH_RECORD_LEN;
const LEGACY_CRC: usize = 2048 - 4;
pub const PRESET_COPIES: usize = 2 * SLOTS;
pub const SECTORS: usize = PRESET_COPIES + 2 * SETLIST_COUNT;
const _: () = assert!(
    RAW + PRESET_LEN <= META
        && D5 + PATCH_BYTES <= CTRL
        && PresetControlMap::WIRE_LEN <= 512
        && PresetMidiConfig::WIRE_LEN <= 512
        && SCENES + PresetScenes::WIRE_LEN <= CHECK
        && SECTORS <= 256
);

fn ogp_crc(data: &[u8]) -> u16 {
    let header = og::crc16_modbus(&data[..8]);
    let preset = og::crc16_modbus(&data[RAW..RAW + PRESET_LEN]);
    (header ^ preset).rotate_left(5)
        ^ og::crc16_modbus(&data[CTRL..CTRL + PresetControlMap::WIRE_LEN])
}

pub fn valid_record(id: u8, data: &[u8; DETAIL_SIZE]) -> bool {
    if id as usize >= PRESET_COPIES {
        return (id as usize) < SECTORS
            && &data[..4] == b"OGS1"
            && data[LIST + 4] == id
            && data[LIST + 5..LIST + 9] == crc32_ieee(&data[..LIST + 5]).to_le_bytes()
            && Setlist::decode_flash_record(&data[..LIST]).is_some();
    }
    if &data[..4] == b"OGEF" {
        return data[4] == id
            && data[5] <= 1
            && data[LEGACY_CRC..2048] == crc32_ieee(&data[..LEGACY_CRC]).to_le_bytes();
    }
    &data[..4] == b"OGP1"
        && data[4..6] == (PRESET_LEN as u16).to_le_bytes()
        && data[6..8] == (PresetControlMap::WIRE_LEN as u16).to_le_bytes()
        && data[8..10] == ogp_crc(data).to_le_bytes()
        && &data[META..META + 4] == b"GP18"
        && data[META + 4] == id
        && data[META + 5] <= 1
        && data[CHECK..] == crc32_ieee(&data[..CHECK]).to_le_bytes()
}

pub fn used_bytes(data: &[u8; DETAIL_SIZE]) -> usize {
    match &data[..4] {
        b"OGEF" => 2048,
        b"OGS1" => (LIST + 9).div_ceil(256) * 256,
        _ => DETAIL_SIZE,
    }
}

impl Sound {
    pub(super) fn capture(n: &FwNode, original: bool) -> Self {
        Self {
            preset: n.preset_snapshot(),
            original,
            ctrl: n.ctrl_map,
            midi: n.midi_cfg,
        }
    }

    pub(super) fn maps_match(&self, n: &FwNode) -> bool {
        self.ctrl == n.ctrl_map && self.midi == n.midi_cfg
    }

    pub(super) fn encode(&self, data: &mut [u8; DETAIL_SIZE], id: u8, patch: &Patch) {
        data.fill(255);
        data[..256].fill(0);
        data[..4].copy_from_slice(b"OGP1");
        data[4..6].copy_from_slice(&(PRESET_LEN as u16).to_le_bytes());
        data[6..8].copy_from_slice(&(PresetControlMap::WIRE_LEN as u16).to_le_bytes());
        data[RAW..RAW + PRESET_LEN].copy_from_slice(&self.preset.raw);
        data[META..META + 4].copy_from_slice(b"GP18");
        data[META + 4] = id;
        data[META + 5] = self.original as u8;
        patch.write_midi(&mut data[D5..D5 + PATCH_BYTES]);
        self.ctrl.encode(
            (&mut data[CTRL..CTRL + PresetControlMap::WIRE_LEN])
                .try_into()
                .unwrap(),
        );
        self.midi.encode(
            (&mut data[MAP..MAP + PresetMidiConfig::WIRE_LEN])
                .try_into()
                .unwrap(),
        );
        self.preset
            .scenes
            .encode(&mut data[SCENES..SCENES + PresetScenes::WIRE_LEN]);
    }

    pub(super) fn restore(&mut self, data: &[u8; DETAIL_SIZE]) -> Option<Patch> {
        let ctrl = PresetControlMap::decode(&data[CTRL..CTRL + PresetControlMap::WIRE_LEN])?;
        let midi = PresetMidiConfig::decode(&data[MAP..MAP + PresetMidiConfig::WIRE_LEN])?;
        let scenes = PresetScenes::decode(&data[SCENES..SCENES + PresetScenes::WIRE_LEN])?;
        let patch = Patch::from_midi(&data[D5..D5 + PATCH_BYTES])?;
        self.preset
            .raw
            .copy_from_slice(&data[RAW..RAW + PRESET_LEN]);
        self.preset.scenes = scenes;
        self.original = data[META + 5] != 0;
        self.ctrl = ctrl;
        self.midi = midi;
        Some(patch)
    }
}

pub(super) fn globals(data: &[u8; DETAIL_SIZE]) -> Option<GlobalSettings> {
    let at = if &data[..4] == b"OGP1" { GLOB } else { GL };
    GlobalSettings::decode(&data[at..at + GlobalSettings::WIRE_LEN])
}

pub(super) fn seal(data: &mut [u8; DETAIL_SIZE]) {
    let crc = ogp_crc(data);
    data[8..10].copy_from_slice(&crc.to_le_bytes());
    let sum = crc32_ieee(&data[..CHECK]);
    data[CHECK..].copy_from_slice(&sum.to_le_bytes());
}

pub(super) fn raw(data: &mut [u8; DETAIL_SIZE]) -> &mut [u8] {
    &mut data[RAW..RAW + PRESET_LEN]
}

impl<H: Platform> Rig<H> {
    pub(super) fn write_graph(
        &mut self,
        id: u8,
        sound: &Sound,
        patch: &Patch,
        rename: bool,
    ) -> bool {
        let data = &mut self.detail;
        sound.encode(data, id, patch);
        H::brief(|n| n.global.encode((&mut data[GLOB..D5]).try_into().unwrap()));
        if rename {
            self.ui.write_name(&mut raw(data)[0x2c..0x3c]);
        }
        seal(data);
        H::write_detail(id, data)
    }

    pub(super) fn load_lists(&mut self) {
        H::with(|n| {
            if let Some(bank) = n.setlist_bank_mut_opt() {
                bank.reset_defaults();
            }
        });
        for (i, latest) in self.lists.iter_mut().enumerate() {
            for page in 0..2 {
                let id = (PRESET_COPIES + 2 * i + page) as u8;
                let data = &mut self.detail;
                if !H::read_detail(id, data) {
                    continue;
                }
                let gen_id = u32::from_le_bytes(data[LIST..LIST + 4].try_into().unwrap());
                if latest.is_some_and(|(_, old)| (gen_id.wrapping_sub(old) as i32) <= 0) {
                    continue;
                }
                if let Some(list) = Setlist::decode_flash_record(&data[..LIST]) {
                    H::with(|n| {
                        if let Some(bank) = n.setlist_bank_mut_opt() {
                            bank.lists[i] = list;
                        }
                    });
                    *latest = Some((id, gen_id));
                }
            }
        }
    }

    // A list is self-contained. Commit the OGS1 header last; with power loss
    // the preceding valid generation remains available at the next boot.
    pub(super) fn persist_setlist(&mut self, idx: u8) -> bool {
        let i = idx as usize;
        let Some(latest) = self.lists.get_mut(i) else {
            return false;
        };
        let (id, generation) = latest.map_or(((PRESET_COPIES + 2 * i) as u8, 1), |(id, g)| {
            (id ^ 1, g.wrapping_add(1))
        });
        let data = &mut self.detail;
        data.fill(255);
        if !H::brief(|n| {
            let Some(bank) = n.setlist_bank_ref() else {
                return false;
            };
            bank.lists[i].encode_flash_record((&mut data[..LIST]).try_into().unwrap());
            true
        }) {
            return false;
        }
        data[LIST..LIST + 4].copy_from_slice(&generation.to_le_bytes());
        data[LIST + 4] = id;
        let sum = crc32_ieee(&data[..LIST + 5]);
        data[LIST + 5..LIST + 9].copy_from_slice(&sum.to_le_bytes());
        if !H::write_detail(id, data) {
            return false;
        }
        *latest = Some((id, generation));
        true
    }
}

// D5 understands only three controls per block. Merge those deltas into an
// existing full sound, leaving the other parameters, assignments and name
// intact. A scene edit must not overwrite the base or unrelated scenes.
impl Sound {
    pub(super) fn merge_projection(&mut self, before: &Patch, patch: &Patch) {
        let raw = &mut self.preset.raw;
        if before.order != patch.order {
            raw[0x78..0x84].copy_from_slice(&patch.order);
        }
        let active = self.preset.scenes.active_scene as usize;
        let scene = &mut self.preset.scenes.scenes[active];
        for i in 0..COUNT {
            let base = 0x84 + i * 0x44;
            let id = u32::from_le_bytes(raw[base + 4..base + 8].try_into().unwrap());
            if og::is_effect_empty(id) {
                continue;
            }
            let bit = 1 << i;
            if (before.enabled ^ patch.enabled) & bit != 0 {
                scene.bypass_mask = (scene.bypass_mask & !bit) | (patch.enabled & bit);
                if active == 0 {
                    raw[base] = u8::from(patch.enabled & bit != 0);
                }
            }
            for k in 0..3 {
                let value = percent(patch, i, k);
                if value == percent(before, i, k) {
                    continue;
                }
                let Some(d) = knob_desc(i, id, k) else {
                    continue;
                };
                let v = og::norm_to_param(d, value as f32 / 100.);
                if active == 0 {
                    let offset = og::preset_param_offset(i, d.param_idx as usize);
                    raw[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
                } else {
                    scene.set_param_override(i as u8, d.param_idx, v);
                }
            }
        }
    }
}
