#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Drive R5's actual USB/DMA and dual-copy asset journal on emulated Cortex-M7."""
import struct
import sys
import zlib
from pathlib import Path

from suite import Suite, INFO
from nor import image

LCD, FX, BULK, NAMES = 0x330e0, 0x330e2, 0x330e6, 0x330ea
IR = 0x37e000 + 18 * 4096     # last IR
UI = IR + 8192
NAME = b"R5 stereo"
LONG = b"Stereo reverb test"


class Assets(Suite):
    max_loops = 480

    def write_sector(self, op, at):
        assert self.writable and (op == 6 or IR <= at < UI + 8192), hex(at)
        return at & ~4095

    def upload(self):
        body = bytearray(8220)
        struct.pack_into("<3H", body, 0, 0x1040, len(body), 9)
        body[12:12+len(NAME)] = NAME
        struct.pack_into("<4sHH", body, 28, b"STIR", 1, 960)
        for i in range(1920):
            struct.pack_into("<i", body, 44+4*i, (i-960)*256)
        start = struct.pack("<BBHII", 1, 0, 9, len(body), zlib.crc32(body))
        assert (yield from self.command(BULK, start))[0] == 1
        for offset in range(0, len(body), 96):
            part = body[offset:offset+96]
            r = yield from self.command(BULK, struct.pack("<BBI", 2, 1, offset) + part)
            assert r[0] == 1 and int.from_bytes(r[4:8], 'little') == offset + len(part)
        self.writable = True
        status = yield from self.command(BULK, b"\x03")
        assert status[:2] == b"\x05\0", status
        assert self.flash[IR:IR+8] == b"OG5A\x01\x09\0\x01"
        assert struct.unpack_from("<1920h", self.flash, IR+256) == tuple(range(-960, 960))

    def session(self):
        assert b'OpenGP180-FW-R5' in (yield from self.command(INFO, b""))
        assert len((yield from self.command(FX, b"\0"))) == 8*56
        if self.expected is None:
            denied = yield from self.command(BULK, bytes([1, 2])+bytes(10))
            assert denied[:2] == bytes([6, 1])
            assert (yield from self.command(BULK, bytes([1, 3])+bytes(10)))[:2] == bytes([6, 1])
            assert not self.mutations
            yield from self.upload()
            names = yield from self.command(NAMES, bytes([1, 1, 9])+LONG)
            assert names[-48:].rstrip(b'\0') == LONG
            before = yield from self.command(LCD, bytes([0, 2]))
            assert len(before) == 256
            self.layout = yield from self.command(LCD, bytes([2, 5, 2]))
            assert self.layout != before
            assert (yield from self.command(LCD, b"\1"+self.layout)) == self.layout
        else:
            name, layout = self.expected
            names = yield from self.command(NAMES, b"\0")
            assert names[-48:].rstrip(b'\0') == name
            assert (yield from self.command(LCD, bytes([0, 2]))) == layout
            assert not self.mutations

    def check(self):
        assert self.done
        if self.expected is None:
            assert [at for op, at, _ in self.mutations if op == 0x20] == [IR, IR+4096, UI, UI+4096]
            assert self.mutations[-1] == (2, UI+4096, 256)


def run(elf, app):
    flash = image(app)
    original = flash[:]
    first = Assets(elf, flash)
    Assets(elf, flash, (LONG, first.layout))
    # Simulate power loss before the IR header, and a damaged newer layout.
    flash[IR+4096:IR+4352] = bytes([255])*256
    flash[UI+4096+300] ^= 1
    Assets(elf, flash, (NAME, first.layout))
    assert original[:IR] == flash[:IR] and original[UI+8192:] == flash[UI+8192:]
    print("PASS R5 USB, OTA rejection, stereo 2x960, rename, layouts, cold boot, interrupted publish and corrupt copy fallback")


if __name__ == "__main__":
    run(*map(Path, sys.argv[1:]))
