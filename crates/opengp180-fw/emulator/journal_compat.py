# SPDX-License-Identifier: GPL-3.0-only
"""Test R4 on synthetic NOR with settings from E2/R1 or presets from R3."""
from pathlib import Path
import argparse
import hashlib
import struct
import subprocess
import sys
import tempfile
from unittest.mock import patch
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import nor
from verify import AmpEdit, Save, check_punky

LEGACY = (0x400000, 0x401000)
START, END = LEGACY[0], 0x414000
GLOBAL = 8 + 1128 + 580  # OGEF header, V9 preset and four OGS1 scenes
CONTROLS = bytes([29, 44, 37, 22, 1, 107, 9])  # MASTER, trim, USB, BT and drums
CALIBRATION = (252, 3352)
STOCK = 2  # 600 MHz


class LegacySave(Save):
    legacy = True
    journal = LEGACY


class LegacyEdit(AmpEdit):
    legacy = True
    journal = LEGACY

    def detents(self, index):
        # K1 edits Gain on the old CHIM30. R2's 1A uses the dual-amp module.
        return (int(index == 34), self.delta if index == 79 else 0, 0, 0)


class SaveUnchanged(Save):
    def detents(self, index):
        return (0, 0, 0, 0)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def make_image(pack, elf):
    with tempfile.TemporaryDirectory() as temp:
        raw = Path(temp) / "app.raw"
        subprocess.run([pack, "--app", elf, raw], check=True)
        return nor.image(raw)


def transfer(pristine, src):
    # Replace the application only. A downgrade must tolerate a populated R2
    # journal next to the untouched original copy.
    out = pristine.copy()
    out[START:nor.JOURNAL_END] = src[START:nor.JOURNAL_END]
    return out


def set_controls(session):
    """Give the older ARM-generated journal non-default settings and valid CRCs."""
    flash, at, detail = session.flash, session.slot, session.detail
    root = at + 256
    flash[root+5:root+12] = CONTROLS
    struct.pack_into("<I", flash, at+16, zlib.crc32(flash[root:root+506]))
    struct.pack_into("<I", flash, at+20, zlib.crc32(flash[at:at+20]))
    settings = detail + GLOBAL
    flash[settings+4] = CONTROLS[2]
    flash[settings+7] = CONTROLS[3]
    flash[settings+22] = STOCK
    struct.pack_into("<HH", flash, settings+27, *CALIBRATION)
    struct.pack_into("<I", flash, detail+2044, zlib.crc32(flash[detail:detail+2044]))


def check_controls(session):
    flash, root = session.flash, session.slot + 256
    settings = session.detail + 1544
    assert flash[root+5:root+12] == CONTROLS, flash[root+5:root+12]
    assert flash[settings+4] == CONTROLS[2] and flash[settings+7] == CONTROLS[3]
    assert flash[settings+22] == STOCK
    assert flash[settings+24:settings+26] == bytes([1, 1])  # external EXP
    assert struct.unpack_from("<HH", flash, settings+27) == CALIBRATION


def check_amp(session):
    raw = session.flash[session.detail+8:session.detail+8+1128]
    amp = struct.unpack_from("<B3xIf", raw, 0x84 + 4*0x44)
    assert amp == (1, 0xe4040002, 27.0), amp
    print(f"  AMP CHIM30 gain={amp[2]} preset={digest(raw)[:16]}")


def same_screen(written, loaded):
    assert written.model == loaded.model, "Recalled model row differs"
    assert written.row == loaded.row, "Recalled parameter row differs"


def main():
    if not __debug__:
        raise SystemExit("Assertions required, run without -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", metavar="ELF", type=Path, help="candidate GP-180 firmware ELF")
    reference = parser.add_mutually_exclusive_group(required=True)
    reference.add_argument("--e2", metavar="PATH", type=Path, help="reference E2 firmware ELF")
    reference.add_argument("--r1", metavar="PATH", type=Path, help="reference R1 firmware ELF")
    parser.add_argument("--pack", metavar="PATH", type=Path, required=True, help="gp180-pack executable")
    reference.add_argument("--r3", metavar="PATH", type=Path, help="reference R3 firmware ELF")
    args = parser.parse_args()
    if args.r3:
        class Ogef(Save):
            legacy = True
        old, new, pack = args.r3.resolve(), args.candidate.resolve(), args.pack.resolve()
        source = make_image(pack, old)
        written = Ogef(old, source, 1, 1, None)
        upgraded = transfer(make_image(pack, new), source)
        before = bytes(upgraded)
        loaded = Ogef(new, upgraded, 1, 0, None)
        same_screen(written, loaded)
        assert upgraded == before
        print("PASS R3 OGEF preset opened by R4 without writing NOR")
        saved = Save(new, upgraded, 2, -1, None)
        check_punky(saved, 2)
        same_screen(saved, Save(new, upgraded, 2, 0, None))
        for start in (written.detail, written.slot):
            assert before[start:start+4096] == upgraded[start:start+4096]
        print("PASS R4 SAVE to OGP1, retained previous R3 sectors, cold restart")
        return
    label = "E2" if args.e2 else "R1"
    old, new = (args.e2 or args.r1).resolve(), args.candidate.resolve()
    print(f"{label} ELF sha256={digest(old.read_bytes())}")
    print(f"Candidate ELF sha256={digest(new.read_bytes())}")
    pack = args.pack.resolve()
    original, candidate = make_image(pack, old), make_image(pack, new)
    assert nor.JOURNAL == (END, END+4096) and nor.DETAIL_BASE == END+8192
    assert nor.JOURNAL_END == 0x4ec000

    legacy = original.copy()
    # Scope the legacy write geometry strictly to the older ARM executable.
    with patch.object(nor, "DETAIL_BASE", START + 8192):
        edited = LegacyEdit(old, legacy, 1, 7, None, e2=bool(args.e2))
    check_amp(edited)
    set_controls(edited)
    reopened = LegacySave(old, legacy, 1, 0, None)
    same_screen(edited, reopened)
    assert legacy[:START] == original[:START] and legacy[END:] == original[END:]
    print(f"PASS {label} 1A long AMP edit, SAVE and cold restart with synthetic device settings")

    upgraded = transfer(candidate, legacy)
    before = upgraded.copy()
    saved = SaveUnchanged(new, upgraded, 1, 1, None)
    check_punky(saved)
    check_controls(saved)
    assert (edited.detail, 64) in saved.reads_nor
    assert saved.model != reopened.model
    assert upgraded[:END] == before[:END] and upgraded[nor.JOURNAL_END:] == before[nor.JOURNAL_END:]
    assert upgraded[START:END] == legacy[START:END]
    print("PASS first R4 SAVE contains 1A Punky, EXP 252..3352, CPU STK and inherited controls")
    print(f"PASS all {END-START} legacy bytes unchanged, SHA256={digest(upgraded[START:END])}")

    cold = Save(new, upgraded, 1, 0, None)
    same_screen(saved, cold)
    assert not any(START <= at < END for at, _ in cold.reads_nor)
    print("PASS R4 cold boot uses its own settings without reading the previous journal")
    back = transfer(original, upgraded)
    rollback = LegacySave(old, back, 1, 0, None)
    same_screen(reopened, rollback)
    check_amp(rollback)
    assert back[START:nor.JOURNAL_END] == upgraded[START:nor.JOURNAL_END]
    print(f"PASS {label} rollback loads original 1A. Synthetic NOR only.")


if __name__ == "__main__":
    main()
