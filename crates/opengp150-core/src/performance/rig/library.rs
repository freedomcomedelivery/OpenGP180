// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 library journal. Keys, not flash addresses, cross the platform
//! boundary. A slot is live only after its payload and final header verify.
use super::suite::Outcome::{self, Packet, Reject};
use super::*;
use og::nam::OPNM_WIRE_LEN;
use og::{
    BulkError, BulkTarget, CUSTOM_LCD_WIRE_LEN as SCREEN, CustomLcdLayout, USER_FX_MAX_BYTES as MAX,
};
const LCD: usize = og::CAB_IR_BANK;
const FX: usize = LCD + 1;
const NAM: usize = FX + og::USER_FX_SLOTS;
const TOTAL: usize = NAM + og::NAM_BANK;
const SCREENS: usize = SCREEN * og::CUSTOM_LCD_SCREEN_COUNT;
const _: () = assert!(LCD == 10 && FX == 11 && NAM == 19 && TOTAL == 34 && SCREENS <= 3840);
type Name = [u8; og::SLOT_LONG_NAME_LEN];
type Header = [u8; 128];
const BLANK: Name = [0; og::SLOT_LONG_NAME_LEN];

/// Two copies per asset. The end of FX slot 6 coincides with the split
/// between the two regions. Each copy includes a dedicated header page.
pub const fn extent(key: usize, copy: u8) -> Option<(u32, usize)> {
    if copy > 1 || key >= TOTAL {
        return None;
    }
    let (first, n) = if key < FX {
        (2 * key, 1)
    } else if key < NAM {
        (2 * FX + (key - FX) * 18, 9)
    } else {
        (2 * FX + og::USER_FX_SLOTS * 18 + (key - NAM) * 4, 2)
    };
    Some(((first + copy as usize * n) as u32, n))
}

fn le(a: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(a[i..i + 4].try_into().unwrap())
}

fn valid_header(key: usize, copy: u8, h: &Header) -> bool {
    let Some((_, n)) = extent(key, copy) else {
        return false;
    };
    let len = le(h, 12) as usize;
    h[..4] == *b"OG5A"
        && h[4..7] == [1, key as u8, copy]
        && h[7] <= u8::from(key < LCD)
        && crc32_ieee(&h[..124]) == le(h, 124)
        && len <= n * 4096 - 256
        && len <= MAX
        && (len == 0
            || if key < LCD {
                if h[7] == 1 {
                    len % 4 == 0 && len <= og::CAB_STEREO_IR_TAPS * 4
                } else {
                    len % 2 == 0 && len <= og::CAB_IR_BANK_TAPS * 2
                }
            } else if key == LCD {
                len == SCREENS
            } else if key < NAM {
                len >= og::USER_FX_HEADER_LEN
            } else {
                len == OPNM_WIRE_LEN
            })
}

pub fn valid_record(key: usize, copy: u8, h: &Header, data: &[u8]) -> bool {
    valid_header(key, copy, h) && le(h, 12) as usize == data.len() && crc32_ieee(data) == le(h, 16)
}

pub(super) struct Library {
    heads: [Option<(u8, u32)>; TOTAL],
    // A read error leaves the generation ambiguous. Do not erase either
    // side of that slot until the next successful mount.
    uncertain: u64,
    bulk: og::BulkTransferEngine,
    input: [u8; MAX],
    data: [u8; MAX],
    layout_due: Option<u32>,
}

impl Library {
    pub(super) const EMPTY: Self = Self {
        heads: [None; TOTAL],
        uncertain: 0,
        bulk: og::BulkTransferEngine::new(),
        input: [0; MAX],
        data: [0; MAX],
        layout_due: None,
    };

    fn validate<H: Platform>(&self, key: usize, len: usize) -> bool {
        let d = &self.data[..len];
        if len == 0 || key < LCD {
            true
        } else if key == LCD {
            d.chunks_exact(SCREEN)
                .enumerate()
                .all(|(i, x)| CustomLcdLayout::decode(x).is_some_and(|s| s.screen_id as usize == i))
        } else if key < NAM {
            og::UserFxHeader::validate_package(d).is_ok()
        } else {
            H::valid_nam(d)
        }
    }

    #[inline(never)]
    fn install<H: Platform>(
        &self,
        key: usize,
        len: usize,
        name: &Name,
        stereo: bool,
        live: bool,
    ) -> bool {
        let data = &self.data[..len];
        H::with(|n| {
            let mut short = [0; 16];
            short[..15].copy_from_slice(&name[..15]);
            if key == LCD {
                for (i, d) in data.chunks_exact(SCREEN).enumerate() {
                    n.set_custom_lcd_screen(i as u8, CustomLcdLayout::decode(d).unwrap());
                }
            } else if (FX..NAM).contains(&key) {
                let slot = key - FX;
                let cb = n.user_fx_cache_flush;
                let rate = n.dsp.sample_rate.max(44100) as f32;
                let Some(bank) = n.dsp.ensure_user_fx_bank() else {
                    return false;
                };
                let Ok(hdr) = bank.load_package(slot, data, cb, rate) else {
                    return false;
                };
                if live {
                    for i in 0..COUNT {
                        if og::user_fx_slot_from_id(n.dsp.slots[i].effect_id) == Some(slot) {
                            n.set_slot_effect_id(i, og::user_fx_effect_id(hdr.category, slot));
                        }
                    }
                }
            } else {
                let slot = if key >= NAM { key - NAM } else { key };
                if len == 0 {
                    n.gp180_forget_asset(key >= NAM, slot);
                } else if key >= NAM {
                    n.restore_nam_bank_slot_long(slot, &short, name, data.try_into().unwrap());
                } else {
                    let taps = len / if stereo { 4 } else { 2 };
                    let unpack = |out: &mut [i16], src: &[u8]| {
                        out.fill(0);
                        for (dst, word) in out.iter_mut().zip(src.chunks_exact(2)) {
                            *dst = i16::from_le_bytes([word[0], word[1]]);
                        }
                    };
                    unpack(&mut n.cab_ir_bank_mut()[slot], &data[..taps * 2]);
                    unpack(&mut n.cab_ir_bank_r_mut()[slot], &data[taps * 2..]);
                    n.commit_restored_cab_slot_in_place_stereo(slot, &short, name, taps, stereo);
                }
                if live {
                    n.gp180_library_changed();
                }
            }
            true
        })
    }

    fn read<H: Platform>(&mut self, key: usize, copy: u8, h: &Header) -> bool {
        let d = &mut self.data[..le(h, 12) as usize];
        if !d.is_empty() && !H::read_asset(key, copy, 256, d) {
            self.uncertain |= 1 << key;
            return false;
        }
        valid_record(key, copy, h, d)
    }

    #[inline(never)]
    pub(super) fn mount<H: Platform>(&mut self) {
        for key in 0..TOTAL {
            let mut headers = [[0; 128]; 2];
            let mut valid = [false; 2];
            for (i, h) in headers.iter_mut().enumerate() {
                if !H::read_asset(key, i as u8, 0, h) {
                    self.uncertain |= 1 << key;
                    continue;
                }
                valid[i] = valid_header(key, i as u8, h);
            }
            let newer = usize::from(
                valid[1]
                    && (!valid[0]
                        || le(&headers[1], 8).wrapping_sub(le(&headers[0], 8)) as i32 > 0),
            );
            for i in [newer, 1 - newer] {
                let h = &headers[i];
                if !valid[i] || !self.read::<H>(key, i as u8, h) {
                    continue;
                }
                let len = le(h, 12) as usize;
                if len == 0
                    || (self.validate::<H>(key, len)
                        && self.install::<H>(
                            key,
                            len,
                            h[20..68].try_into().unwrap(),
                            h[7] == 1,
                            false,
                        ))
                {
                    self.heads[key] = Some((i as u8, le(h, 8)));
                    break;
                }
            }
        }
    }

    #[inline(never)]
    fn publish<H: Platform>(
        &mut self,
        key: usize,
        len: usize,
        name: &Name,
        stereo: bool,
    ) -> Result<(), BulkError> {
        let (copy, generation) =
            self.heads[key].map_or((0, 1), |(c, g)| (c ^ 1, g.wrapping_add(1)));
        let mut h = [0u8; 128];
        h[..4].copy_from_slice(b"OG5A");
        h[4..8].copy_from_slice(&[1, key as u8, copy, stereo as u8]);
        h[8..12].copy_from_slice(&generation.to_le_bytes());
        h[12..16].copy_from_slice(&(len as u32).to_le_bytes());
        let data = &self.data[..len];
        h[16..20].copy_from_slice(&crc32_ieee(data).to_le_bytes());
        h[20..68].copy_from_slice(name);
        let check = crc32_ieee(&h[..124]);
        h[124..].copy_from_slice(&check.to_le_bytes());
        if !valid_header(key, copy, &h) || !self.validate::<H>(key, len) {
            return Err(BulkError::InvalidImage);
        }
        if self.uncertain & (1 << key) != 0 || !H::write_asset(key, copy, &h, data) {
            return Err(BulkError::FlashWriteFailed);
        }
        self.heads[key] = Some((copy, generation));
        Ok(())
    }

    fn rename<H: Platform>(&mut self, key: usize, raw: Option<&[u8]>) -> bool {
        let mut name = BLANK;
        let mut len = 0;
        let mut stereo = false;
        if let Some(raw) = raw {
            og::sanitize_model_display_name(raw, &mut name);
            let Some((copy, generation)) = self.heads[key] else {
                return false;
            };
            let mut h = [0; 128];
            if name[0] == 0
                || !H::read_asset(key, copy, 0, &mut h)
                || !valid_header(key, copy, &h)
                || le(&h, 8) != generation
                || le(&h, 12) == 0
                || !self.read::<H>(key, copy, &h)
            {
                return false;
            }
            len = le(&h, 12) as usize;
            stereo = h[7] == 1;
            if h[20..68] == name {
                return true;
            }
        }
        self.publish::<H>(key, len, &name, stereo).is_ok()
            && self.install::<H>(key, len, &name, stereo, true)
    }

    fn capture<H: Platform>(&mut self) {
        H::brief(|n| {
            for (i, buf) in self.data[..SCREENS].chunks_exact_mut(SCREEN).enumerate() {
                n.custom_lcd_screen(i as u8).encode(buf.try_into().unwrap());
            }
        });
    }

    pub(super) fn background<H: Platform>(&mut self, p: &mut Player, now: u32) {
        if H::brief(|n| core::mem::take(&mut n.pending_lcd_layout_save)) {
            self.layout_due = Some(now.wrapping_add(650));
        }
        if self
            .layout_due
            .is_some_and(|t| now.wrapping_sub(t) < 0x8000_0000)
        {
            self.layout_due = None;
            self.capture::<H>();
            if self.publish::<H>(LCD, SCREENS, &BLANK, false).is_err() {
                p.write_error = true;
            }
        }
    }

    #[inline(never)]
    fn import<H: Platform>(&mut self) -> Result<(), BulkError> {
        let slot = self.bulk.slot as usize;
        let body = &self.input[..self.bulk.total_len as usize];
        let mut name = BLANK;
        let mut stereo = false;
        let (key, len) = match self.bulk.target {
            BulkTarget::UserFx if slot < og::USER_FX_SLOTS => {
                self.data[..body.len()].copy_from_slice(body);
                (FX + slot, body.len())
            }
            BulkTarget::CabIr | BulkTarget::Nam => {
                let nam = self.bulk.target == BulkTarget::Nam;
                let tag = if nam { 0x1050u16 } else { 0x1040u16 };
                if body.len() != 8220
                    || body[..2] != tag.to_le_bytes()
                    || body[2..4] != 8220u16.to_le_bytes()
                    || body[4..6] != self.bulk.slot.to_le_bytes()
                    || slot >= if nam { og::NAM_BANK } else { og::CAB_IR_BANK }
                {
                    return Err(BulkError::InvalidArgs);
                }
                og::sanitize_model_display_name(
                    if body[8168..8172] == *b"NM48" {
                        &body[8172..]
                    } else {
                        &body[12..27]
                    },
                    &mut name,
                );
                let payload = &body[28..];
                if nam {
                    self.data[..OPNM_WIRE_LEN].copy_from_slice(&payload[..OPNM_WIRE_LEN]);
                    (NAM + slot, OPNM_WIRE_LEN)
                } else {
                    if payload.starts_with(&og::nam::OPNM_MAGIC) {
                        return Err(BulkError::InvalidImage);
                    }
                    stereo = payload.starts_with(&og::STIR_MAGIC);
                    let raw = if stereo {
                        let taps = u16::from_le_bytes([payload[6], payload[7]]) as usize;
                        if !(1..=og::CAB_STEREO_IR_TAPS).contains(&taps) {
                            return Err(BulkError::InvalidImage);
                        }
                        &payload[16..16 + 8 * taps]
                    } else {
                        &payload[..4 * og::CAB_IR_BANK_TAPS]
                    };
                    for (out, word) in self.data.chunks_exact_mut(2).zip(raw.chunks_exact(4)) {
                        let q = (i32::from_le_bytes(word.try_into().unwrap()) >> 8)
                            .clamp(-32768, 32767) as i16;
                        out.copy_from_slice(&q.to_le_bytes());
                    }
                    (slot, raw.len() / 2)
                }
            }
            _ => return Err(BulkError::InvalidArgs),
        };
        self.publish::<H>(key, len, &name, stereo)?;
        if !self.install::<H>(key, len, &name, stereo, true) {
            return Err(BulkError::InvalidImage);
        }
        Ok(())
    }

    #[inline(never)]
    fn transfer<H: Platform>(&mut self, body: &[u8]) -> og::BulkStatus {
        match body {
            [og::BULK_OP_START, kind, a, b, ..] if body.len() == 12 => {
                let slot = u16::from_le_bytes([*a, *b]);
                let target = BulkTarget::from_u8(*kind);
                let total = le(body, 4);
                let valid = match target {
                    Some(BulkTarget::CabIr) => slot < og::CAB_IR_BANK as u16 && total == 8220,
                    Some(BulkTarget::Nam) => slot < og::NAM_BANK as u16 && total == 8220,
                    Some(BulkTarget::UserFx) => {
                        slot < og::USER_FX_SLOTS as u16
                            && (og::USER_FX_HEADER_LEN..=MAX).contains(&(total as usize))
                    }
                    _ => false,
                };
                if valid {
                    return self.bulk.start(
                        target.unwrap(),
                        slot,
                        total,
                        le(body, 8),
                        100,
                        true,
                        MAX,
                    );
                }
                self.bulk.fail_flash(BulkError::InvalidArgs);
            }
            [og::BULK_OP_CHUNK, ..] if body.len() > 6 => {
                return self
                    .bulk
                    .receive_chunk(le(body, 2), &body[6..], true, &mut self.input)
                    .0;
            }
            [og::BULK_OP_COMMIT] => {
                if self.bulk.begin_commit(&self.input).is_ok() {
                    match self.import::<H>() {
                        Ok(()) => self.bulk.finish_flash(),
                        Err(e) => self.bulk.fail_flash(e),
                    }
                }
            }
            [og::BULK_OP_STATUS] => {}
            [og::BULK_OP_ABORT] => self.bulk.abort(),
            _ => self.bulk.fail_flash(BulkError::InvalidArgs),
        }
        self.bulk.status()
    }
}

impl<H: Platform> Rig<H> {
    #[inline(never)]
    fn layout(&mut self, mounted: bool, body: &[u8], mut send: impl FnMut(&[u8])) -> Outcome {
        let (id, new, activate) = match body {
            [] | [0] | [0, _] => (body.get(1).copied().unwrap_or(0), None, false),
            [1, bytes @ ..] if mounted => {
                let Some(l) = CustomLcdLayout::decode(bytes) else {
                    return Reject;
                };
                let activate = l.activate_custom_view();
                (l.screen_id, Some(l), activate)
            }
            [2, tpl, ..] if mounted && *tpl <= 6 && body.len() <= 3 => {
                let id = body.get(2).copied().unwrap_or(0);
                let mut l = CustomLcdLayout::factory_template_for_screen(*tpl, id);
                l.flags |= og::CUSTOM_LCD_FLAG_ENABLED;
                (id, Some(l), false)
            }
            _ => return Reject,
        };
        if id as usize >= og::CUSTOM_LCD_SCREEN_COUNT {
            return Reject;
        }
        if let Some(mut layout) = new {
            layout.sanitize();
            self.library.capture::<H>();
            let off = id as usize * SCREEN;
            layout.encode(
                (&mut self.library.data[off..off + SCREEN])
                    .try_into()
                    .unwrap(),
            );
            if self
                .library
                .publish::<H>(LCD, SCREENS, &BLANK, false)
                .is_err()
            {
                return Reject;
            }
            self.library.layout_due = None;
            H::brief(|n| {
                n.set_custom_lcd_screen(id, layout);
                n.pending_lcd_layout_save = false;
                if activate {
                    n.global.startup_view = og::STARTUP_VIEW_CUSTOM;
                    n.pending_lcd_view_activate = true;
                    self.globals_due = Some(self.ui.midi_ms().wrapping_add(800));
                }
            });
            self.full = true;
        }
        let mut out = [0; SCREEN];
        H::brief(|n| n.custom_lcd_screen(id).encode(&mut out));
        send(&out);
        Packet
    }

    #[inline(never)]
    fn user_fx(
        &mut self,
        p: &mut Player,
        mounted: bool,
        body: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> Outcome {
        let op = body.first().copied().unwrap_or(0);
        let slot = body.get(1).copied().unwrap_or_default() as usize;
        if slot >= og::USER_FX_SLOTS || (op > 0 && body.len() < 2) {
            return Reject;
        }
        match op {
            0 | 1 => {}
            2 if mounted && body.len() == 3 => {
                let data = &mut self.library.data;
                let Some(len) = H::with(|n| {
                    let rt = &n.dsp.user_fx_bank_ref()?.slots[slot];
                    if !rt.occupied {
                        return None;
                    }
                    let len = rt.pkg_len as usize;
                    data[..len].copy_from_slice(&rt.code[..len]);
                    Some(len)
                }) else {
                    return Reject;
                };
                if !og::UserFxHeader::reclassify_package(&mut data[..len], body[2])
                    || self
                        .library
                        .publish::<H>(FX + slot, len, &BLANK, false)
                        .is_err()
                {
                    return Reject;
                }
            }
            3 if mounted => {
                if self
                    .library
                    .publish::<H>(FX + slot, 0, &BLANK, false)
                    .is_err()
                {
                    return Reject;
                }
            }
            4 if body.len() == 3 && (body[2] as usize) < COUNT => {
                if !H::brief(|n| {
                    n.dsp.user_fx_bank_ref().is_some_and(|b| {
                        let rt = &b.slots[slot];
                        rt.occupied
                            && n.can_set_slot_effect(
                                body[2] as usize,
                                og::user_fx_effect_id(rt.header.category, slot),
                            )
                    })
                }) {
                    return Reject;
                }
            }
            _ => return Reject,
        }
        let mut out = [0; og::USER_FX_SLOTS * og::UserFxSlotSummary::WIRE_LEN];
        let mut size = 0;
        let action = |n: &mut FwNode| {
            n.user_fx_reply(body, |d| {
                size = d.len();
                out[..size].copy_from_slice(d);
            });
            n.dirty_user_fx_mask = 0;
            n.erase_user_fx_mask = 0;
            true
        };
        if op == 4
            || (op >= 2
                && H::brief(|n| {
                    n.dsp
                        .slots
                        .iter()
                        .any(|s| og::user_fx_slot_from_id(s.effect_id) == Some(slot))
                }))
        {
            if !self.edit(p, action) {
                return Reject;
            }
        } else {
            H::with(action);
        }
        self.full |= op >= 2;
        send(&out[..size]);
        Packet
    }

    #[inline(never)]
    pub(super) fn library_cmd(
        &mut self,
        p: &mut Player,
        mounted: bool,
        cmd: u32,
        body: &[u8],
        mut send: impl FnMut(&[u8]),
    ) -> Outcome {
        match cmd {
            og::CMD_SLOTS_CAB | og::CMD_SLOTS_NAM => send(&H::brief(|n| n.slot_summary(cmd))),
            og::CMD_CUSTOM_SLOT_NAMES => {
                match body {
                    [] | [0] => {}
                    [op @ (1 | 2), kind, slot, tail @ ..] if mounted => {
                        let key = match kind {
                            0 if (*slot as usize) < og::NAM_BANK => NAM + *slot as usize,
                            1 if (*slot as usize) < og::CAB_IR_BANK => *slot as usize,
                            _ => return Reject,
                        };
                        if (*op == 2 && !tail.is_empty())
                            || !self.library.rename::<H>(key, (*op == 1).then_some(tail))
                        {
                            return Reject;
                        }
                        self.full = true;
                    }
                    _ => return Reject,
                }
                send(&H::brief(|n| n.slot_names()));
            }
            og::CMD_CUSTOM_LCD_LAYOUT => return self.layout(mounted, body, send),
            og::CMD_CUSTOM_USER_FX => return self.user_fx(p, mounted, body, send),
            og::CMD_CUSTOM_BULK_XFER if mounted => {
                let mut out = [0; og::BulkStatus::WIRE_LEN];
                let status = self.library.transfer::<H>(body);
                self.full |= status.state == og::BulkState::Done;
                status.encode(&mut out);
                send(&out);
            }
            _ => return Reject,
        }
        Packet
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Board;
    use super::*;
    #[test]
    fn regions_tile_both_gaps_and_never_straddle_the_presets() {
        let mut next = 0;
        for key in 0..TOTAL {
            for copy in 0..2 {
                let (first, size) = extent(key, copy).unwrap();
                assert_eq!(first, next);
                next += size as u32;
                assert!(next <= 130 || first >= 130);
                assert!(
                    size * 4096
                        >= 256
                            + if key < LCD {
                                og::CAB_STEREO_IR_TAPS * 4
                            } else if key == LCD {
                                SCREENS
                            } else if key < NAM {
                                MAX
                            } else {
                                OPNM_WIRE_LEN
                            }
                );
            }
            assert!(extent(key, 2).is_none());
        }
        assert_eq!(next, 226);
        assert!(extent(TOTAL, 0).is_none());
    }

    #[test]
    fn invalid_images_cannot_publish_or_delete_a_slot() {
        let mut lib = Library::EMPTY;
        for (target, slot, length, error) in [
            (1, 15, 8220, 1),
            (0, 10, 8220, 1),
            (3, 8, 256, 1),
            (2, 0, 256, 1),
            (1, 0, 8220, 4),
            (0, 0, 8220, 3),
            (3, 0, 256, 4),
        ] {
            let mut start = [1, target, slot, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            start[4..8].copy_from_slice(&(length as u32).to_le_bytes());
            let mut payload = [0; 8220 + 6];
            payload[0] = 2;
            if target == 1 {
                payload[6..10].copy_from_slice(&[0x50, 0x10, 0x1c, 0x20]);
            }
            if error != 3 {
                start[8..].copy_from_slice(&crc32_ieee(&payload[6..6 + length]).to_le_bytes());
            }
            let mut st = lib.transfer::<Board>(&start);
            if error != 1 {
                assert_eq!(st.state, og::BulkState::Receiving);
                lib.transfer::<Board>(&payload[..6 + length]);
                st = lib.transfer::<Board>(&[3]);
            }
            assert_eq!(st.state, og::BulkState::Error);
            assert_eq!(st.error as u8, error);
            assert!(lib.heads.iter().all(Option::is_none));
        }
        assert!(!lib.rename::<Board>(0, None)); // test platform rejects the NOR write
        assert!(lib.heads[0].is_none());
    }
}
