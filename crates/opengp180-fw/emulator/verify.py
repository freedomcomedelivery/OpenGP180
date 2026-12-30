# SPDX-License-Identifier: GPL-3.0-only
"""Execute the GP-180 ARM firmware and inspect its virtual peripherals."""
import argparse
from hashlib import sha256
from pathlib import Path
import struct
import zlib

import board
from board import CYCLES, MAGIC
from display import Panel
import nor as boot
from nor import BANK, JOURNAL, PROFILE, SIZE

SNAP = 1 << 10
MODE, GLOBAL, BACK = 1 << 15, 1 << 12, 1 << 14
ROW = 320 * 3  # RGB888 in the decoded panel buffer
INTERVAL = 50  # 50 polls of 4 ms, enough to transfer the buffered LCD.
PRESSES = (MODE,) * 5 + (GLOBAL, BACK)
FRAMES = ("home", "mode1", "mode2", "mode3", "mode4", "mode5", "global", "back")


class Performance(boot.Pedal):
    def __init__(self, elf, flash, lcd_dir, reload=False, usb=False):
        self.reload = reload
        self.sustained = not (reload or usb)
        self.frames = {}
        super().__init__(elf, flash, audio=not usb, lcd_dir=lcd_dir, usb=usb)

    def button(self, n):
        # 8 ms debounce on each edge. Let the DSP run first.
        index, phase = divmod(n - INTERVAL - 1, INTERVAL)
        return PRESSES[index] if 0 <= index < len(PRESSES) and phase < 6 else 0

    def write_sector(self, op, at):
        raise AssertionError(f"unexpected NOR mutation {op:#x} at {at:#x}")

    def capture(self, n):
        name = FRAMES[n // INTERVAL - 1]
        assert self.lcd.left == 0 and self.lcd.pixels >= 320*240
        screen = b"".join(self.lcd.rows)
        self.frames[name] = sha256(screen).hexdigest()
        # The on-screen mode notice hides the middle of the chain for 1 s.
        # Compare the header, upper chain and controls outside that notice.
        if name == "home":
            self.home = screen
        if name == "mode5":
            assert screen[:96*ROW] == self.home[:96*ROW]
            assert screen[190*ROW:] == self.home[190*ROW:]
        if self.lcd_dir:
            self.lcd_dir.mkdir(parents=True, exist_ok=True)
            self.lcd.save(self.lcd_dir / f"gp180-{name}.png")
        print(f"LCD {name:7s} {self.frames[name][:12]} {self.lcd.pixels} pixels", flush=True)

    @staticmethod
    def time(n):
        return min(n, 4)*64 + max(n-4, 0)*4

    def tick(self, cpu, access, addr, size, value, data):
        if getattr(self, "in_audio", False):
            self.set32(CYCLES, (self.get(CYCLES) + 1) & 0xffffffff)
            return
        status = struct.unpack("<8I", cpu.mem_read(self.sym["C1_STATUS"], 32))
        magic, n, ms, raw, down, patch, power, flags = status
        if magic == MAGIC and n != self.loops:
            assert n == self.loops + 1 and ms == self.time(n-1), status
            assert len(self.scans) == n + 1 and power == 1, status
            assert raw == self.button(n) and down == self.button(n-2), status
            live = self.codec and (n in (3, 4) or self.sustained and n >= 3)
            assert flags == 1 | (2 if self.usb and n >= 2 else 0) | (4 if live else 0), status
            if self.usb and n == 2:
                self.midi_reply(status)
            self.loops = n
            if n % INTERVAL == 0:
                self.capture(n)
                if self.usb or self.reload or n == len(FRAMES) * INTERVAL:
                    cpu.emu_stop()
        self.set32(CYCLES, (0xfff00000 + self.time(self.loops) * 600000) & 0xffffffff)

    def check(self):
        assert self.loops >= 4, (self.loops, hex(self.cpu.reg_read(board.arm.UC_ARM_REG_PC)))
        assert len(self.lcd.colors) >= 5 and self.lcd.ops[:2] == [1, 0x11] and 0x29 in self.lcd.ops
        assert not self.mutations
        assert self.get(self.symbol("gp180_store::MOUNTED"), 1)
        for slot in JOURNAL:
            assert (slot, 24) in self.reads_nor, hex(slot)
        assert self.get(self.symbol("gp180_profile::VALID"), 1)
        data = self.cpu.mem_read(self.symbol("gp180_profile::BUFFER"), SIZE)
        assert data == self.flash[PROFILE:PROFILE+SIZE] and data[:4] == b"VTSI"
        assert (BANK+56, 40) in self.reads_nor
        assert sum(n for at, n in self.reads_nor if PROFILE <= at < PROFILE+SIZE) >= SIZE
        s2, length = struct.unpack_from("<II", self.flash, boot.APP+28)
        assert self.cpu.mem_read(0x80000000, length) == self.flash[s2:s2+length]
        if self.reload:
            assert sum(n for at, n in self.reads_nor if s2 <= at < s2+length) >= length
            print(f"PASS missing S2 reloaded through virtual FlexSPI, {length} bytes checked")
        if not self.reload and not self.usb:
            assert tuple(self.frames) == FRAMES
            assert len({self.frames[f"mode{i}"] for i in range(1, 6)}) == 5, self.frames
            assert self.frames["global"] != self.frames["back"] == self.frames["home"]
            print("PASS five MODE presses return to Preset, GLOBAL, BACK and RGB565 LCD traffic")
        print("PASS Performance reset, ITCM, S2 CRC, SDRAM, two journal reads, synthetic Impulse A and unchanged NOR")


def crc16(buf):
    crc=0xffff
    for b in buf:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0xa001 if crc & 1 else 0)
    return crc


def verify_ogp1(raw, copy):
    # Independent reader for the GP-150 OGP1 layout and checksum.
    assert struct.unpack_from("<4sHH",raw)==(b"OGP1",1128,84)
    crc=crc16(raw[:8]) ^ crc16(raw[256:256+1128])
    crc=((crc<<5 | crc>>11) & 0xffff) ^ crc16(raw[2304:2304+84])
    assert crc == int.from_bytes(raw[8:10],"little")
    assert raw[2816:2820]==b"PMD1"
    assert raw[1536:1542]==b"GP18"+bytes([copy,1])
    assert zlib.crc32(raw[:-4])==int.from_bytes(raw[-4:],"little")


class Save(boot.Pedal):
    """Exercise SAVE through the physical buttons with two alternating copies."""

    commit_at, finish_at = 8, 50
    prefix = ""
    target = 0  # 1A
    journal = JOURNAL

    def __init__(self, elf, flash, gen, delta, lcd_dir, *, e2=False):
        self.e2 = e2  # Only the reference needs BACK after a successful write.
        self.gen, self.delta = gen, delta
        self.slot = self.journal[gen-1]
        self.detail = self.slot + (self.target + 1) * 0x2000
        super().__init__(elf, flash, lcd_dir=lcd_dir)

    def detents(self, index):
        return (0, self.delta if index == 2 else 0, 0, 0)

    def button(self, n):
        if self.delta:
            if n in (self.commit_at-4, self.commit_at-3, self.commit_at, self.commit_at+1):
                return boot.SAVE
            if self.e2 and n in (self.commit_at+4, self.commit_at+5):
                return BACK
        return 0

    def write_sector(self, op, at):
        assert self.delta and self.loops == self.commit_at, (self.loops, op, hex(at))
        if op == 6:
            return self.slot
        assert at & ~4095 in (self.slot, self.detail), hex(at)
        return at & ~4095

    def tick(self, cpu, access, addr, size, value, data):
        magic, n, ms, raw, down, patch, power, flags = struct.unpack(
            "<8I", cpu.mem_read(self.sym["C1_STATUS"], 32))
        if magic == MAGIC and n != self.loops:
            assert n == self.loops + 1 and ms == (n-1)*64 and flags == power == 1
            assert raw == self.button(n) and down == self.button(n-1)
            self.loops = n
            if n == self.finish_at:
                cpu.emu_stop()
        self.set32(CYCLES, (0xfff00000 + self.loops*38400000) & 0xffffffff)

    def check(self):
        assert self.loops == self.finish_at and self.lcd.left == 0
        self.row = b"".join(self.lcd.rows[190:211])
        self.model = b"".join(self.lcd.rows[137:159])
        if self.lcd_dir:
            action = "save" if self.delta else "boot"
            self.lcd_dir.mkdir(parents=True, exist_ok=True)
            self.lcd.save(self.lcd_dir / f"gp180-{self.prefix}{action}{self.gen}.png")
        diag = tuple(self.get(self.symbol(f"gp180_store::DIAG (.{i})")) for i in range(4))
        assert diag == (0xef7018, 3 if self.delta else 2, self.gen, self.slot), diag
        legacy=getattr(self,"legacy",False)
        if self.delta:
            writes = [(0x20, self.detail, 0)]
            pages=range(8) if legacy else (15,14,13,12,11,9,6,5,4,3,2,1,0)
            writes += [(2, self.detail+i*256, 256) for i in pages]
            writes += [(0x20, self.slot, 0), (2, self.slot+256, 256),
                       (2, self.slot+512, 250), (2, self.slot, 24)]
            assert self.mutations == writes, self.mutations
        else:
            assert not self.mutations and (self.detail, 64) in self.reads_nor
        flash, at = self.flash, self.slot
        ident, schema, n, gen, crc, hcrc = struct.unpack_from("<8sHHIII", flash, at)
        assert (ident, schema, n, gen) == (b"OG180-SV", 1, 506, self.gen)
        body = flash[at+256:at+256+n]
        assert zlib.crc32(flash[at:at+20]) == hcrc and zlib.crc32(body) == crc
        assert body[:4] == b"ODP3" and body[492:496] == b"OGE1"
        assert body[496+self.target] == gen
        copy = self.target*2 + gen - 1
        assert body[505] == copy+1
        if legacy:
            raw = flash[self.detail:self.detail+2048]
            assert raw[:6] == b"OGEF" + bytes([copy, 1]), raw[:6]
            assert zlib.crc32(raw[:-4]) == int.from_bytes(raw[-4:], "little")
        else:
            verify_ogp1(flash[self.detail:self.detail+4096],copy)
        print(f"PASS {'SAVE' if self.delta else 'restart'} gen {gen}, OGE1 {at:#x}, {'OGEF' if legacy else 'OGP1'} {self.detail:#x}")


class SaveMenu(Save):
    """Read the panel output through the whole rename, cancel and retry flow."""
    prefix = "target-"
    target = 4  # 2B, the fifth slot
    commit_at, finish_at = 216, 260
    captures = {
        14: "initial", 40: "mode-held", 84: "mode-wrap", 98: "prompt",
        112: "slot", 126: "cursor", 140: "rename", 156: "cancel",
        170: "reopen", 184: "repeat", 198: "failed", 214: "retry",
    }

    def __init__(self, elf, flash, lcd_dir):
        self.screens = {}
        super().__init__(elf, flash, 1, 1, lcd_dir)

    def button(self, n):
        if 16 <= n <= 26 or (42 <= n <= 55 and (n - 42) % 4 < 2):
            return MODE
        if n in (86, 87, 158, 159, 186, 187, self.commit_at, self.commit_at+1):
            return boot.SAVE
        if n in (142, 143):
            return BACK
        return 0

    def detents(self, index):
        # Choose 2B, move to the fifth character, and advance y to z.
        if index in (100, 172):
            return (0, 0, 4, 0)
        if index in (114, 174):
            return (0, 4, 0, 0)
        if index in (128, 176):
            return (0, 0, 0, 1)
        return (0, 0, 0, 0)

    def tick(self, *args):
        super().tick(*args)
        n = self.loops
        if n == 184:
            self.sfdp[0] = 0  # reject unsafe flash geometry on first confirmation
        elif n == 198:
            assert self.get(self.symbol("gp180_store::DIAG (.1)")) == 8
            assert not self.mutations
            self.sfdp[0] = ord("S")
        if n not in self.captures:
            return
        name = self.captures[n]
        assert self.lcd.left == 0
        self.screens[name] = b"".join(self.lcd.rows)
        if self.lcd_dir:
            self.lcd_dir.mkdir(parents=True, exist_ok=True)
            self.lcd.save(self.lcd_dir / f"gp180-{self.prefix}{name}.png")

    def check(self):
        super().check()
        screens = self.screens
        assert screens["initial"] != screens["mode-held"]
        assert screens["mode-wrap"] == screens["initial"], "Mode notice left pixels on Home"
        assert screens["cancel"] == screens["initial"], "Cancel changed Home"
        assert screens["prompt"] == screens["reopen"]
        # The original SAVE / RENAME PRESET frame has a separate slot row
        # and sixteen cursor cells. Check each edit independently.
        slot, name = slice(74*ROW, 92*ROW), slice(106*ROW, 136*ROW)
        assert screens["slot"][slot] != screens["prompt"][slot]
        assert screens["cursor"][name] != screens["slot"][name]
        assert screens["rename"][name] != screens["cursor"][name]
        assert screens["rename"] == screens["repeat"]
        assert screens["failed"] != screens["retry"] == screens["rename"]
        raw_name = self.flash[self.detail+256+0x2c:self.detail+256+0x3c]
        # The bank and slot live in the record header. Do not replace the
        # beginning of an edited title with the destination slot number.
        assert raw_name == b"Punkz".ljust(16, b"\0"), raw_name
        payload = self.slot + 256
        assert (self.flash[payload+14], self.flash[payload+4]) == divmod(self.target, 3)
        print("PASS held MODE cycles once, K2 targets 2B, K1/K3 rename, BACK cancels, "
              "bad flash geometry keeps dialog open, retry commits once")


class AmpEdit(Save):
    """Open the model selector with a long AMP press, then save from Home."""
    commit_at, finish_at = 90, 132
    prefix = "amp-"

    def button(self, n):
        if 16 <= n <= 26:
            return 1 << 4
        if n in (62, 63):
            return boot.PARA
        if n in (66, 67):
            return BACK
        return super().button(n)

    def detents(self, index):
        # PARA in the editor changes Src A. On Home Gain A is on K2.
        delta = self.delta if index == 79 else 0
        if self.e2:
            return (int(index == 34), delta, 0, 0)
        return (int(index == 34), 0, delta, 0)

    def tick(self, *args):
        super().tick(*args)
        if self.loops == 60 and self.lcd_dir:
            self.lcd_dir.mkdir(parents=True, exist_ok=True)
            self.lcd.save(self.lcd_dir / "gp180-amp-editor.png")


def check_punky(session, source=2, gain=66):
    """Decode the saved sound, independently of the projected MIDI controls."""
    raw = session.flash[session.detail+256:session.detail+256+1128]
    assert raw[0x2c:0x3c] == b"Punky".ljust(16, b"\0")
    amp = struct.unpack_from("<B3xI8f", raw, 0x84 + 4*0x44)
    assert amp == (1, 0xe40c0001, source, gain, 58, 64, 72, 62, 7, 70), amp


def editor(elf, flash, lcd_dir):
    copy = flash.copy()
    edited = AmpEdit(elf, copy, 1, 7, lcd_dir)
    check_punky(edited, 3, 73)
    restored = Save(elf, copy, 1, 0, None)
    assert (edited.model, edited.row) == (restored.model, restored.row)
    print("PASS 1A Punky, long AMP, Src A 2 to 3, K2 Gain A 66 to 73, SAVE and LCD after reboot")


def storage(elf, flash, lcd_dir):
    before = bytes(flash)
    one = Save(elf, flash, 1, 1, lcd_dir)
    check_punky(one, 3)
    assert one.row == Save(elf, flash, 1, 0, lcd_dir).row
    two = Save(elf, flash, 2, -1, lcd_dir)
    check_punky(two, 2)
    assert one.row != two.row and two.row == Save(elf, flash, 2, 0, lcd_dir).row
    end = two.detail + 4096
    assert flash[:JOURNAL[0]] == before[:JOURNAL[0]] and flash[end:] == before[end:]
    flash[JOURNAL[1] + 256 + 17] ^= 1
    assert one.row == Save(elf, flash, 1, 0, None).row
    print("PASS K1 Src A edits survive two resets, damaged second root selects first copy")


class Native(Performance):
    def button(self, n):
        return 0

    def detents(self, n):
        # In the default chain PARA selects SNP one position before AMP.
        # Move gain/output, then select Impulse B and return to Impulse A.
        return {6: (-1, 0, 0, 0), 10: (0, 1, 0, 1), 22: (0, 0, 1, 0),
                34: (0, 0, -1, 0)}.get(n, (0, 0, 0, 0))

    def tick(self, *args):
        super().tick(*args)
        if self.loops >= 44:
            self.cpu.emu_stop()

    def audio(self):
        super().audio()
        if self.loops not in (8, 20, 32, 42):
            return
        assert self.get(self.symbol("gp180_engine::ORIGINAL"), 1)
        assert self.get(self.symbol("gp180_profile::VALID"), 1)
        enabled = self.get(self.symbol("gp180_audio::SETTINGS")) & SNAP
        blocks = self.get(self.symbol("gp180_audio::SNAP_BLOCKS"))
        gain, output = (struct.unpack("<f", self.cpu.mem_read(
            self.symbol("gp180_profile::" + k + "_GAIN"), 4))[0] for k in ("IN", "OUT"))
        if self.loops == 8:
            assert not enabled and not blocks
            self.before = gain, output
            return
        if self.loops == 20:
            assert gain > self.before[0] and output > self.before[1]
        assert enabled and blocks >= (self.loops - 10) * 3
        assert any(self.cpu.mem_read(self.symbol("gp180_profile::STATE"), 256))
        slot = int(self.loops == 32)
        offset = PROFILE + slot * 4096
        data = self.cpu.mem_read(self.symbol("gp180_profile::BUFFER"), SIZE)
        assert data[:4] == b"VTSI" and data == self.flash[offset:offset+SIZE]
        print(f"PASS {'Impulse B' if slot else 'Impulse A'}: {blocks} native blocks, "
              f"gain {gain:.3f}, output {output:.3f}", flush=True)

    def check(self):
        assert self.loops == 44 and not self.mutations
        assert self.get(self.symbol("gp180_audio::SNAP_BLOCKS")) >= 96
        print("PASS synthetic VTSI, encoder selection and all three parameters")


def main():
    if not __debug__:
        raise SystemExit("Run without -O, assertions are required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    parser.add_argument("application", type=Path)
    parser.add_argument("--lcd-dir", type=Path, help="export LCD traffic to PNG")
    args = parser.parse_args()
    # Check the image actually sent to the bootloader, independently of ELF symbols.
    app = args.application.read_bytes()
    signature = b"OGPB\x01\x00\x00\x00"
    assert app.count(signature) == 1, "expected one build record"
    pos = app.index(signature)
    record = app[pos:pos+48]
    assert zlib.crc32(record[:44]) == struct.unpack_from("<I", record, 44)[0]
    version = record[20:44].rstrip(b"\0").decode("ascii")
    print("PASS OGPB", int.from_bytes(record[8:12], "little"), record[12:20].decode("ascii"), version)
    flash = boot.image(args.application)
    before = sha256(flash).digest()
    Performance(args.elf, flash, args.lcd_dir)
    Performance(args.elf, flash, None, reload=True)
    Performance(args.elf, flash, None, usb=True)
    Native(args.elf, flash, None)
    normal = Panel(args.elf, flash, "te", args.lcd_dir)
    for mode in ("no-te", "stuck", "lost", "startup"):
        assert Panel(args.elf, flash, mode, args.lcd_dir).rgb == normal.rgb
    print("PASS identical LCD output on all five paths")
    assert sha256(flash).digest() == before
    SaveMenu(args.elf, flash.copy(), args.lcd_dir)
    editor(args.elf, flash, args.lcd_dir)
    storage(args.elf, flash, args.lcd_dir)


if __name__ == "__main__":
    main()
