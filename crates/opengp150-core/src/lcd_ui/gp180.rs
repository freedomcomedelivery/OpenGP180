// SPDX-License-Identifier: GPL-3.0-only
//! GP-180 panel data for the shared LCD renderer. Only frames submitted
//! through render_gp180_board use these bindings, even in a mixed build.
use super::{LcdSink, LcdUiState, UiPage, UiRenderCache, render_ui_frame};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Gp180Panel {
    pub native_snap: bool,
    pub master: u8,
    pub bypass: bool,
    pub exp: Option<u8>,
}

struct BoardSink<'a, S> {
    sink: &'a mut S,
    panel: Gp180Panel,
}

impl<S: LcdSink> LcdSink for BoardSink<'_, S> {
    fn gp180_panel(&self) -> Option<Gp180Panel> {
        Some(self.panel)
    }

    fn fill_solid(&mut self, x0: u16, y0: u16, x1: u16, y1: u16, color: u16) {
        self.sink.fill_solid(x0, y0, x1, y1, color);
    }

    fn draw_char(&mut self, x: u16, y: u16, ch: u8, fg: u16, bg: u16, scale: u8) {
        self.sink.draw_char(x, y, ch, fg, bg, scale);
    }

    fn draw_icon_16x12(&mut self, x: u16, y: u16, icon: &[u16; 12], fg: u16, bg: u16) {
        self.sink.draw_icon_16x12(x, y, icon, fg, bg);
    }
}

pub fn render_gp180_board<S: LcdSink>(
    sink: &mut S,
    cache: &mut UiRenderCache,
    state: &LcdUiState<'_>,
    full_clear: bool,
    panel: Gp180Panel,
) {
    // The buffered LCD retains pixels in gaps between chain tiles. Erase the
    // backing frame when removing overlays before computing the DMA diff.
    let leaving_overlay = cache.prev.as_ref().is_some_and(|prev| {
        (prev.mode_toast_hash != 0 && state.mode_toast.is_none())
            || (prev.tuner_enabled && !state.tuner_enabled)
            || (prev.stomp_help_open && !state.stomp_help_open)
    });
    render_ui_frame(
        &mut BoardSink { sink, panel },
        cache,
        state,
        full_clear || leaving_overlay,
    );
}

pub(super) fn begin_frame(
    sink: &impl LcdSink,
    cache: &mut UiRenderCache,
    page: UiPage,
) -> (Option<Gp180Panel>, Option<Gp180Panel>) {
    // A changed layout must clear the pixels retained by the other editor.
    let panel = sink.gp180_panel();
    let previous = core::mem::replace(&mut cache.panel, panel);
    if panel.is_some() != previous.is_some()
        || (page == UiPage::BlockParams
            && panel.map(|p| p.native_snap) != previous.map(|p| p.native_snap))
    {
        cache.invalidate();
    }
    (panel, previous)
}

pub(super) const HELP: [([u8; 22], [&[u8]; 8]); 4] = [
    (
        *b"1/5 BLOCKS & CONTROLS ",
        [
            b"Turn PARA to select a block",
            b"Press PARA to edit its parameters",
            b"Hold PARA in Home to edit the chain",
            b"K1 moves, K2 sets type, K3 sets route",
            b"Hold PARA in editor to toggle block",
            b"Hold a block key for model selection",
            b"Press SAVE to store or rename",
            b"The top MASTER sets overall volume",
        ],
    ),
    (
        *b"2/5 MODES & SWITCHES  ",
        [
            b"MODE cycles five footswitch modes",
            b"Preset mode uses switches A / B / C",
            b"Press active preset again for bypass",
            b"Stomp: A/B/C assignable in Suite",
            b"Scene steps back on A, forward on B",
            b"Hybrid: A preset, B scene, C tap",
            b"Setlist: K1 list, A/B song, C tap",
            b"SAVE: K1 cursor, K2 slot, K3 letter",
        ],
    ),
    (
        *b"3/5 3-MIN SDRAM LOOPER",
        [
            b"Open Looper in GLOBAL or hold A+B",
            b"Choose A+B action in System settings",
            b"A cycles record, playback and overdub",
            b"B stops playback, hold B to clear",
            b"Press C or PARA to undo an overdub",
            b"K1 switches PreFX and PostFX",
            b"K2 sets level, K3 sets feedback",
            b"Press BACK to leave the looper",
        ],
    ),
    (
        *b"4/5 DRUM, BT & SYSTEM ",
        [
            b"Tap A+B together to open the tuner",
            b"Hold A for tap tempo, tap A to repeat",
            b"Tap DRUM to play, hold for settings",
            b"K1 style, K2 tempo, K3 drum level",
            b"BT toggles Bluetooth on and off",
            b"GLOBAL opens audio, MIDI and system",
            b"Assign quick knobs in GLOBAL > System",
            b"Update at power on with A+B+PARA",
        ],
    ),
];

#[test]
fn panel_labels_use_banks_and_keep_gp150_slot_numbers() {
    for (slot, panel, original) in [
        (1, b" 1A ", b"P001"),
        (10, b" 4A ", b"P010"),
        (27, b" 9C ", b"P027"),
        (28, b"10A ", b"P028"),
        (98, b"33B ", b"P098"),
        (99, b"33C ", b"P099"),
    ] {
        for (gp180, expected) in [(true, panel), (false, original)] {
            let mut label = *b"P001*";
            super::format_preset_label(gp180, slot, &mut label);
            assert_eq!(&label[..4], expected);
            assert_eq!(label[4], b'*');
        }
    }
}
