# SPDX-License-Identifier: GPL-3.0-only
"""Synthetic 16 MiB NOR with a loader image and two generated SnapTone impulses."""
import struct
import zlib

import unicorn as uc
from board import Board, GPIO2

FLEX, APP = 0x402a8000, 0x38000
JOURNAL = (0x414000, 0x415000)
DETAIL_BASE, JOURNAL_END = 0x416000, 0x4ec000
BANK, PROFILE, SIZE = 0x740000, 0x744000, 2696
SAVE, PARA = 1 << 13, 1 << 16
ENCODERS = (0x403c8008, 0x403cc008, 0x403d0008, 0x403d4008)


def impulse(gain):
    # Generate a valid VTSI record with two identity IIR stages and a single
    # non-zero tap in each FIR. No vendor profiles, IRs or factory dumps.
    data = bytearray(SIZE)
    data[:4] = b"VTSI"
    for offset, value in ((4, SIZE), (20, 2560), (124, 128), (128, 128), (132, 512)):
        struct.pack_into("<I", data, offset, value)
    for offset in (24, 64):
        struct.pack_into("<d", data, offset, 1.)
    struct.pack_into("<4f", data, 104, .1, .2, 10., 5.)
    struct.pack_into("<f", data, 136, gain)
    struct.pack_into("<f", data, 648, 1.)
    crc = 0xffff
    for v in data[12:]:
        crc ^= v
        for _ in range(8):
            crc = (crc >> 1) ^ (0xa001 if crc & 1 else 0)
    struct.pack_into(">H", data, 8, crc)
    return data


def image(app_path):
    app = app_path.read_bytes()
    s1, n1, dst1, s2, n2, dst2 = struct.unpack_from("<6I", app, 16)
    assert (s1, dst1, s2, dst2) == (APP+40, 0, APP+40+n1, 0x80000000)
    assert 12 < n1 <= 224 << 10 and 4 <= n2 <= 3 << 20 and not (n1 | n2) & 3
    assert APP + len(app) == s2+n2+2 <= 0x37e000 and app[-2:] == bytes(2)
    crc = zlib.crc32(app[s2-APP:-2])
    assert struct.unpack_from("<4sII", app, s2-APP-12) == (b"S2C1", n2, crc)
    flash = bytearray([255]) * (16 << 20)
    flash[APP:APP+len(app)] = app
    flash[BANK:BANK+16] = bytes.fromhex("fa5affff 00100300 28650010 64000000")
    for i in range(2):
        struct.pack_into("<BBHI32s", flash, BANK+56+40*i, 0x5a, i+1, i+1,
                         0x0f000000+i, b"Impulse " + bytes([65+i]))
        at = PROFILE + i * 4096
        flash[at:at+SIZE] = impulse(1.0 / (i+1))
    return flash


class Pedal(Board):
    def __init__(self, elf, flash, audio=False, lcd_dir=None, usb=False):
        self.flash = flash
        self.busy = self.status = self.intr = self.pending = 0
        self.mutations, self.reads_nor = [], []
        self.sfdp = bytearray(64)
        self.sfdp[:16] = b"SFDP\x06\x01\0\xff\0\x06\x01\x0b\x10\0\0\xff"
        struct.pack_into("<I", self.sfdp, 20, 0x07ffffff)
        self.sfdp[44:46] = bytes([12, 0x20])
        self.sfdp[56] = 0x80
        super().__init__(elf, codec=audio, lcd_dir=lcd_dir, usb=usb)

    def symbol(self, component):
        addr, = (a for name, a in self.sym.items() if "::" + component in name)
        return addr

    def set32(self, addr, value):
        # Replace the base fixture's deliberately stuck FlexSPI reset. Match
        # the observed loader handoff and start with unconfigured NOR pads.
        if addr == FLEX and value == 1 and not hasattr(self, "attached"):
            self.attached = True
            for a, v in ((0x400fc080, 0xffffffff), (0x400fc078, 0xffffffff),
                         (0x400fc01c, 0x67130840), (0x400fc00c, 0x100),
                         (FLEX, 0xffff8010), (FLEX + 0x60, 0x4000),
                         (FLEX + 0x80, 2), (FLEX + 0xe0, 3)):
                super().set32(a, v)
            for a in range(0x401f81ec, 0x401f8204, 4):
                super().set32(a, 1)
            for kind, hook in ((uc.UC_HOOK_MEM_WRITE, self.nor_write),
                               (uc.UC_HOOK_MEM_READ, self.nor_read)):
                self.cpu.hook_add(kind, hook, begin=FLEX, end=FLEX+4095)
            return
        super().set32(addr, value)

    def nor_read(self, cpu, access, addr, size, value, data):
        if addr == FLEX:
            super().set32(FLEX, self.get(FLEX) & ~1)
        elif addr == FLEX + 0x14:
            self.set32(addr, self.intr)

    def nor_write(self, cpu, access, addr, size, value, data):
        assert size == 4 and self.get(0x400fc080) & 0xc00 == 0xc00
        if addr == FLEX + 0x14:
            self.intr &= ~value
            if self.pending and value == 0x40:
                count = min(8, self.pending)
                chunk = cpu.mem_read(FLEX + 0x180, count)
                for i, b in enumerate(chunk):
                    self.flash[self.tx_at + i] &= b
                self.pending -= count
                self.tx_at += count
                if not self.pending:
                    self.status, self.busy, self.intr = 0, 1, 1
                else:
                    self.intr = 0x40
            return
        if addr != FLEX + 0xb0:
            return
        assert value == 1 and not self.pending and self.get(FLEX + 0x1c) == 1
        assert self.get(0x400fc01c) == 0x25930840 and self.get(FLEX) == 0xffff1700
        at, ctrl = self.get(FLEX + 0xa0), self.get(FLEX + 0xa4)
        assert ctrl >> 16 == 15
        n = ctrl & 65535
        lut = struct.unpack("<4I", cpu.mem_read(FLEX+0x2f0, 16))
        op = lut[0] & 255
        assert lut[2:] == (0, 0)
        assert lut[:2] == {
            0x9f: (0x2404049f, 0), 0x05: (0x24040405, 0), 0x35: (0x24040435, 0),
            0x0b: (0x0818040b, 0x24043008), 0x5a: (0x0818045a, 0x24043008),
            0x06: (0x0406, 0), 0x20: (0x08180420, 0), 0x02: (0x08180402, 0x2004)
        }[op]
        assert not self.busy or op == 5
        self.intr = 1
        if op == 0x9f:
            reply = bytes.fromhex("ef7018")
        elif op == 0x05:
            reply = bytes([self.status | self.busy])
            self.busy = 0
        elif op == 0x35:
            reply = bytes([2])
        elif op == 0x5a:
            reply = self.sfdp[at:at+n]
        elif op == 0x0b:
            assert APP <= at < at+n <= 0x54c000 or BANK <= at < at+n <= 0x7c0000
            self.reads_nor.append((at, n))
            reply = self.flash[at:at+n]
        else:
            # No WREN on first SAVE press, nor during an unedited reboot.
            sector = self.write_sector(op, at)
            if op == 6:
                assert at == n == self.status == 0
                self.status = 2
                return
            assert self.status == 2
            self.mutations.append((op, at, n))
            if op == 0x20:
                assert at == sector and n == 0
                self.flash[at:at+4096] = b"\xff" * 4096
                self.status, self.busy = 0, 1
            else:
                if sector >= DETAIL_BASE or 0x37e000 <= sector < 0x400000:
                    assert sector < 0x54c000 and op == 2 and 0 <= at-sector < 4096
                    assert not at % 256 and n == 256
                else:
                    # OGE1 uses 506 bytes. OGE2 needs a third payload page.
                    assert op == 2 and (at-sector, n) in (
                        (0, 24), (256, 256), (512, 250), (512, 256), (768, 84))
                self.tx_at, self.pending, self.intr = at, n, 0x40
            return
        assert n == len(reply) and 1 <= n <= 64
        cpu.mem_write(FLEX+0x100, bytes(reply))
        self.set32(FLEX+0xf0, (n+7)//8)

    def write_sector(self, op, at):
        raise AssertionError(f"unexpected NOR mutation {op:#x} at {at:#x}")

    def button(self, n):
        return 0

    def detents(self, index):
        return (0, 0, 0, 0)

    def read_input(self, cpu, access, addr, size, value, data):
        if addr == GPIO2 + 8 and self.bits == 0:
            index = len(self.scans)
            steps = self.detents(index)
            for posdh, delta in zip(ENCODERS, steps):
                cpu.mem_write(posdh, struct.pack("<h", delta*4))
        super().read_input(cpu, access, addr, size, value, data)
