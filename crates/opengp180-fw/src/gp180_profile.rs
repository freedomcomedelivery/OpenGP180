// SPDX-License-Identifier: GPL-3.0-only
//! Two profile buffers. The foreground validates a complete VTSI before
//! the audio thread switches to it. No flash access in DMA10.
use crate::{
    gp180_play::{Patch, Player, SNAP},
    gp180_store,
};
use core::ptr::addr_of_mut;
use opengp150_core::snaptone::{self, CatalogEntry, Error, Profile, State};

#[cfg_attr(target_os = "none", unsafe(link_section = ".sdram_bss"))]
static mut BUFFER: [u8; 4096] = [0; 4096];
// Keep coefficients in cacheable OCRAM. The filter history remains in DTCM
// while the larger NAM mirror occupies SDRAM on GP-180.
#[cfg_attr(target_os = "none", unsafe(link_section = ".ocram_bss"))]
static mut MODELS: [Profile; 2] = [const { Profile::zeroed() }; 2];
static mut STATE: State = State::zeroed();
static mut ACTIVE: usize = 0;
static mut IN_GAIN: f32 = 0.;
static mut OUT_GAIN: f32 = 0.;
static mut VALID: bool = false;
static mut RESET: bool = false;

unsafe fn load(index: u8, slot: usize) -> Result<[u8; 12], u8> {
    if index >= snaptone::COUNT {
        return Err(3);
    }
    unsafe {
        let bytes = &mut *addr_of_mut!(BUFFER);
        // Look up the active directory before reading the requested row.
        // A changed library can leave a retired directory on page zero.
        let mut headers = [[0; snaptone::HEADER_BYTES]; snaptone::DIRECTORY_PAGES];
        let address = |i: usize| snaptone::BANK_BASE + (i * snaptone::PAGE_BYTES) as u32;
        for (i, h) in headers.iter_mut().enumerate() {
            if !gp180_store::read(address(i), h) {
                return Err(1);
            }
        }
        let page = snaptone::active_directory(&headers).map_err(|_| 3u8)?;
        let row = &mut bytes[..snaptone::ENTRY_BYTES];
        if !gp180_store::read(address(page) + CatalogEntry::entry_offset(index), row) {
            return Err(1);
        }
        let e = CatalogEntry::parse(row, index)
            .map_err(|v| if v == Error::Empty { 2u8 } else { 3u8 })?;
        if !gp180_store::read(e.flash_addr(), &mut bytes[..snaptone::PROFILE_BYTES]) {
            return Err(1);
        }
        let profile = &mut *addr_of_mut!(MODELS).cast::<Profile>().add(slot);
        profile
            .load(&bytes[..snaptone::PROFILE_BYTES])
            .map_err(|_| 3u8)?;
        let mut name = [b' '; 12];
        for (v, b) in name.iter_mut().zip(e.name) {
            if b == 0 {
                break;
            }
            *v = if b.is_ascii_graphic() {
                b.to_ascii_uppercase()
            } else {
                b' '
            };
        }
        Ok(name)
    }
}

// Only the foreground writes the inactive buffer. This switch and the
// corresponding preset publication run with interrupts masked.
pub struct Library {
    pending: Option<usize>,
    last: Option<u8>,
}
impl Library {
    pub const fn new() -> Self {
        Self {
            pending: None,
            last: None,
        }
    }
    // Foreground only, after audio::update has published any pending buffer.
    // Validate references in the inactive model without moving the live one.
    pub unsafe fn valid(&mut self, index: u8) -> bool {
        self.pending.is_none() && unsafe { load(index, ACTIVE ^ 1) }.is_ok()
    }
    pub unsafe fn prepare(&mut self, p: &mut Player, previous: Patch, pc: u8) {
        // A Suite effect may occupy the physical SNAP key. Its enabled
        // bit belongs to that effect, independent of the native library.
        if !p.native_slot {
            p.cursor = None;
            p.profile_error = 0;
            return;
        }
        let request = p.patch().profile;
        if p.cursor.is_some() && p.profile_error != 0 {
            if request != p.loaded && p.patch().enabled & (1 << SNAP) != 0 {
                p.reject_profile(p.patch(), p.preset);
            }
            return;
        }
        if self.last == Some(request)
            && p.profile_error != 0
            && (p.patch().enabled & (1 << SNAP)) == 0
        {
            return;
        }
        if p.loaded == request {
            if p.profile_error != 0 && previous.profile != request {
                p.profile_error = 0;
            }
            return;
        }
        self.last = Some(request);
        let slot = unsafe { ACTIVE } ^ 1;
        match unsafe { load(request, slot) } {
            Ok(name) => {
                self.pending = Some(slot);
                p.loaded = request;
                p.profile_name = name;
                p.profile_error = 0;
            }
            Err(e) => {
                p.reject_profile(previous, pc);
                p.profile_error = e;
            }
        }
    }
    pub unsafe fn publish(&mut self) {
        if let Some(slot) = self.pending.take() {
            unsafe {
                ACTIVE = slot;
                VALID = true;
                RESET = true;
            }
        }
    }
}
pub unsafe fn processor(gain: u8, out: u8) -> impl FnMut(f32) -> f32 {
    unsafe {
        let state = &mut *addr_of_mut!(STATE);
        if RESET {
            state.reset();
            IN_GAIN = 0.;
            OUT_GAIN = 0.;
            RESET = false;
        }
        let input = snaptone::slew_gain(&mut *addr_of_mut!(IN_GAIN), gain);
        let output = snaptone::slew_gain(&mut *addr_of_mut!(OUT_GAIN), out);
        let profile = &*addr_of_mut!(MODELS).cast::<Profile>().add(ACTIVE);
        move |x| {
            if VALID {
                state.process(profile, x * input) * output
            } else {
                x
            }
        }
    }
}
