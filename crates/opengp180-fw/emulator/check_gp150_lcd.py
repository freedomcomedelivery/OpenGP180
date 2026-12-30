#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Compare 93 GP-150 RGB565 frames with a trusted upstream Git ref, on the host."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[3]
CORE = Path("crates/opengp150-core")

# Both renderers use the same core, settings, fonts, and upstream test fixtures.
FRAMES = r"""
use opengp150_core::{*, looper::LooperStatus, midi::PresetMidiConfig};
include!("fixtures.rs");

struct Screen(Vec<u16>);
impl LcdSink for Screen {
    fn fill_solid(&mut self, x: u16, y: u16, x1: u16, y1: u16, color: u16) {
        assert!(x <= x1 && y <= y1 && x1 < 320 && y1 < 240);
        for row in y..=y1 {
            let offset = row as usize * 320;
            self.0[offset + x as usize..=offset + x1 as usize].fill(color);
        }
    }
}

pub fn frames() -> Vec<(String, Vec<u16>)> {
    use UiPage::*;
    let mut frames = vec![];
    let layout = dense_custom_layout();
    let midi = PresetMidiConfig::default();
    let slots = core::array::from_fn(|i| i as u8);
    let ids = core::array::from_fn(|i| effect_id_for_model(i, 0));
    let params = [[50.0; MAX_SLOT_PARAMS]; 12];
    for mode in VIEW_MODE_CYCLE_ORDER {
        let mut global = GlobalSettings::default();
        global.startup_view = mode;
        let mut screen = Screen(vec![0; 320 * 240]);
        let mut cache = UiRenderCache::new();
        for page in [Home, BlockParams, EditChain, GlobalMenu, GlobalEqMenu, ExpMenu, StompGig,
                     Looper, DrumMenu, HelpGuide, SavePrompt, SetlistDeck, AutoTrimWizard,
                     CustomMain, QuickKnobMenu] {
            let mut state = make_state(&global, &layout, &ids, &params, &slots, &slots,
                                       &[0; 12], &midi, 72, 58, page);
            state.fssd_knobs = build_custom_quick_knobs(global.home_quick_knobs, 75, 128, -4,
                                                        &ids, &params, 4, 0xff);
            let mut draw = |state: &LcdUiState, kind: &str| {
                render_ui_frame(&mut screen, &mut cache, state, kind == "full");
                frames.push((format!("mode {mode} {page:?} {kind}"), screen.0.clone()));
            };
            draw(&state, "full");
            state.battery_pct = 255;
            state.cpu_pct = 87;
            state.param_cursor = 1;
            state.preset_dirty = true;
            state.slot = 9;
            state.stomp_help_open = page == StompGig;
            state.help_page = 4;
            draw(&state, "incremental");
            if page == Home {
                state.tuner_enabled = true;
                draw(&state, "tuner");
            }
        }
    }
    frames
}
"""

MAIN = r"""
#![allow(dead_code)]
pub use opengp150_core::*;
mod reference;
mod before { use crate::reference::*; include!("frames.rs"); }
mod after { use opengp150_core::lcd_ui::*; include!("frames.rs"); }

fn main() {
    let (old, new) = (before::frames(), after::frames());
    assert_eq!((old.len(), new.len()), (93, 93));
    for ((name, expected), (_, actual)) in old.into_iter().zip(new) {
        if let Some(i) = expected.iter().zip(&actual).position(|(a, b)| a != b) {
            panic!("{name} at ({}, {}): expected {:04x}, got {:04x}",
                   i % 320, i / 320, expected[i], actual[i]);
        }
    }
}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ref", nargs="?", default="8655e3b", help="Local upstream release or commit")
    ref = parser.parse_args().ref
    commit = subprocess.check_output(["git", "rev-parse", "--verify", "--end-of-options",
                                      ref + "^{commit}"], cwd=ROOT, text=True).strip()
    lcd = subprocess.check_output(["git", "show", f"{commit}:{CORE.as_posix()}/src/lcd_ui.rs"], cwd=ROOT)
    fixtures = (ROOT / "tests/custom_view_perf_tests.rs").read_text(encoding="utf-8")
    start = fixtures.index("fn dense_custom_layout(")
    end = fixtures.index("#[test]", fixtures.index("fn make_state", start))
    with tempfile.TemporaryDirectory() as tmp:
        project = Path(tmp)
        (project / "Cargo.toml").write_text(
            '[package]\nname="gp150-lcd-check"\nversion="0.0.0"\nedition="2024"\n[workspace]\n'
            '[dependencies.opengp150-core]\npath=' + json.dumps(str(ROOT / CORE)), encoding="utf-8")
        src = project / "src"
        src.mkdir()
        (src / "reference.rs").write_bytes(lcd)
        (src / "fixtures.rs").write_text(fixtures[start:end], encoding="utf-8")
        (src / "frames.rs").write_text(FRAMES, encoding="utf-8")
        (src / "main.rs").write_text(MAIN, encoding="utf-8")
        for flags in ([], ["--features", "opengp150-core/gp180-board"]):
            mode = "gp180-board" if flags else "default"
            subprocess.run(["cargo", "run", "--quiet", "--offline", *flags], cwd=project, check=True)
            print(f"PASS {mode}: 93 GP-150 frames match {commit[:8]} pixel for pixel", flush=True)


if __name__ == "__main__":
    main()
