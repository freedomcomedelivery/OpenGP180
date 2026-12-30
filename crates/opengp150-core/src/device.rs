// SPDX-License-Identifier: GPL-3.0-only
//! Device identities used by the GP-180 firmware and its image marker.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Device {
    Gp150 = 0,
    Gp180 = 1,
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub usb_vid: u16,
    pub usb_pid: u16,
    pub preset_id: u16,
}

impl Device {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Gp150 => "GP-150",
            Self::Gp180 => "GP-180",
        }
    }

    /// E2 package marker. The text is followed by little-endian USB VID, PID,
    /// preset ID, the board byte and the marker schema version.
    pub const fn elf_marker(self) -> [u8; 24] {
        let mut marker = *b"OPENGP:GP-000:v1\0\0\0\0\0\0\0\0";
        let name = self.name().as_bytes();
        let mut i = 0;
        while i < name.len() {
            marker[7 + i] = name[i];
            i += 1;
        }
        let profile = self.profile();
        let ids = [profile.usb_vid, profile.usb_pid, profile.preset_id];
        i = 0;
        while i < ids.len() {
            let le = ids[i].to_le_bytes();
            marker[16 + 2 * i] = le[0];
            marker[17 + 2 * i] = le[1];
            i += 1;
        }
        marker[22] = self as u8;
        marker[23] = 1;
        marker
    }

    pub const fn profile(self) -> Profile {
        let (usb_pid, preset_id) = match self {
            Self::Gp150 => (0x0186, crate::DEVICE_ID_GP150),
            Self::Gp180 => (0x0188, 0x1800),
        };
        Profile {
            usb_vid: 0x84ef,
            usb_pid,
            preset_id,
        }
    }
}

/// Shared electrical parameters observed in both application images.
/// Pin numbers are local to the GPIO bank named in each field.
pub mod io {
    pub const SR_GPIO2: [u8; 5] = [11, 14, 21, 24, 25]; // SCK, latch, load, MISO, MOSI
    pub const SR_DIRECT_LED_GPIO2: u8 = 15;
    pub const LCD_GPIO2: [u8; 2] = [7, 1]; // reset, D/C
    pub const LCD_SIZE: [u16; 2] = [320, 240];
    pub const CODEC_GPIO1_RESET: u8 = 28;
    pub const NOMINAL_HZ: u32 = 600_000_000;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_has_a_binary_board_identity_after_the_label() {
        assert_eq!(
            Device::Gp150.elf_marker(),
            *b"OPENGP:GP-150:v1\xef\x84\x86\x01\x00\x15\x00\x01"
        );
        assert_eq!(
            Device::Gp180.elf_marker(),
            *b"OPENGP:GP-180:v1\xef\x84\x88\x01\x00\x18\x01\x01"
        );
    }
}
