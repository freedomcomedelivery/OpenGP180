#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Run GP-180 BLE MIDI bank transactions against the ARM ELF and synthetic NOR.

The simulated module transfers SysEx via SPI DMA. Only the in-memory journal
changes, including across the cold boots and fault injection below.
"""
import argparse
from collections import deque
from hashlib import sha256
from pathlib import Path
import struct
import zlib

from board import CYCLES, DMA, GPIO1, GPIO2
from nor import DETAIL_BASE, JOURNAL, JOURNAL_END, Pedal, SAVE, image

A, B = JOURNAL
RX, TX = DMA + 0x1300, DMA + 0x1100
SPI = 0x40394000
TRIGGER, READY = 1 << 9, 1 << 8
PREFIX = b"\xf0\x7dGP"
READ, RESPONSE, WRITE, SELECT, ALL, LIVE = 0x30, 0x31, 0x32, 0x34, 3, 127


def crc(data):
    x = 0
    for b in data:
        x ^= b
        for _ in range(8):
            x = ((x << 1) ^ (0x31 if x & 128 else 0)) & 255
    return x


def wire(data):
    return bytes([0x7f, crc(data) & 127]) + data


def rmt(seq, channel, cmd, payload):
    data = bytes([0, channel, cmd, 0]) + payload
    msg = struct.pack("<BBH", 1, crc(data), len(data)) + data
    for i in range(0, len(msg), 162):
        yield wire(bytes([len(msg) % 128, len(msg) // 128, i % 128, i // 128, seq,
                          1 + i // 162]) + msg[i:i+162])


def packed(x):
    return bytes((x >> i) & 127 for i in range(0, 32, 7))


def frame(data):
    return PREFIX + data + packed(zlib.crc32(data)) + b"\xf7"


def read(bank, slot=ALL):
    return PREFIX + bytes([READ, bank, slot, 247])


def write(bank, slot, generation, data):
    return frame(bytes([WRITE, bank, slot]) + packed(generation) + data)


def select(bank, slot, generation):
    return frame(bytes([SELECT, bank, slot]) + packed(generation))


def test(request, gen, data=b"", status=0, current=(0, 0), sector=None, details=()):
    reply = bytes([RESPONSE]) + request[4:7] + bytes([status, *current]) + packed(gen) + data
    return request, frame(reply), sector, details


def patch(mask, values):
    order = [0, 1, 2, 3, 10, 4, 5, 6, 7, 8, 9, 11]
    second = [50] * 12
    third = [50] * 12
    second[8] = third[2] = third[5] = 100
    return bytes([mask & 127, mask >> 7, *values, *order, 0, 50, *second, *third])


# Reference MIDI projections of OpenGP150's two opening sounds.
PUNKY = bytes.fromhex(
    "71142b3f3200093a28261608324e000102030a0405060708090b0032"
    "0026323e421c3d354e1f3200313932483a4537341c053200")
CLEAN = bytes.fromhex(
    "3014283f32302d37002d1e1c324b0102030a040005060708090b0032"
    "00263237371f303a4e2d3200363932373c57323726053200")
DEFAULTS = CLEAN * 3
D5 = b"".join([
    patch(0x3f3, [27, 30, 46, 36, 20, 38, 63, 38, 31, 20, 50, 100]),
    patch(0x279, [27, 25, 58, 20, 46, 52, 38, 28, 29, 12, 50, 100]),
    patch(0x37b, [30, 18, 65, 35, 52, 61, 55, 32, 38, 16, 50, 100]),
])
GLOBALS = bytes([0, 29, 50, 50, 35, 0, 100, 14, 0, 0, 0, 0])


def seed_odp3(flash, bank, sector):
    data = bytearray(506)
    data[:16] = b"ODP3" + GLOBALS
    for i in range(3):
        part = bank[52*i:52*(i+1)]
        offset = 16 + i*28
        struct.pack_into("<H", data, offset, part[0] | (part[1] << 7))
        data[offset+2:offset+28] = part[2:28]
        data[108+24*i:132+24*i] = part[28:]
    data[180:492] = DEFAULTS * 2
    data[492:496] = b"OGE1"
    data[496:499] = bytes([3]*3)
    h = struct.pack("<8sHHII", b"OG180-SV", 1, len(data), 7, zlib.crc32(data))
    flash[sector:sector+4096] = b"\xff" * 4096
    flash[sector:sector+24] = h + struct.pack("<I", zlib.crc32(h))
    flash[sector+256:sector+256+len(data)] = data


def detail_address(copy):
    assert 0 <= copy < 198
    return DETAIL_BASE + copy * 4096


def check_record(flash, sector, generation, details, request):
    ident, schema, n, gen, crc, hcrc = struct.unpack_from("<8sHHIII", flash, sector)
    assert (ident, schema, n, gen) == (b"OG180-SV", 1, 596 if details else 506, generation)
    assert hcrc == zlib.crc32(flash[sector:sector+20])
    body = flash[sector+256:sector+256+n]
    assert crc == zlib.crc32(body)
    assert body[:16] == b"ODP3" + GLOBALS
    # Imported slots switch to D5 data, leaving all other refs alone.
    refs = bytearray(100 if details else 10)
    refs[:3] = bytes([3]*3)
    if generation >= 9:
        refs[3:6] = bytes([3]*3)
    if not details:
        assert body[492:] == b"OGE1" + refs, body[492:]
        return
    refs[96:99] = bytes([1, 1, 1 if generation == 10 else 2])
    assert body[492:] == b"OGE2" + refs, body[492:]
    for i, copy in enumerate(details):
        at = detail_address(copy)
        data = flash[at:at+2048]
        assert data[:7] == b"OGEF" + bytes([copy, 0, 1])
        assert data[1804:1856] == request[12+i*52:12+(i+1)*52]
        assert zlib.crc32(data[:-4]) == int.from_bytes(data[-4:], "little")
        assert flash[at+2048:at+4096] == b"\xff" * 2048


class BankPedal(Pedal):
    """Clock a virtual BLE module and check the firmware's actual DMA frames."""
    def __init__(self, elf, flash, tests):
        self.tests = tests
        self.incoming, self.responses = deque(), []
        self.spi_pending = bytearray()
        self.session = False
        self.cycles = 0
        self.seq = 1
        self.allowed = None
        self.details = ()
        super().__init__(elf, flash)

    def button(self, n):
        return 1 << 11 if n in (2, 3) else 0

    def write_sector(self, op, at):
        assert self.allowed in (A, B), ("unexpected NOR mutation", self.loops, op, at)
        if at >= DETAIL_BASE:
            sector = at & ~4095
            assert sector in map(detail_address, self.details), ("unexpected detail", hex(at))
            return sector
        return self.allowed

    def output(self, cpu, access, addr, size, value, data):
        if addr in (GPIO2+4, GPIO2+0x84, GPIO2+0x88) and value & (TRIGGER | READY):
            if addr == GPIO2+0x84 and value == TRIGGER:
                self.transfer()
            return
        super().output(cpu, access, addr, size, value, data)

    def transfer(self):
        assert self.get(RX) == SPI + 0x77 and self.get(TX + 16) == SPI + 0x67
        src, dest = self.get(TX), self.get(RX + 16)
        assert self.get(RX + 22, 2) == 172
        self.set32(SPI + 0x14, 0)
        self.set32(DMA + 0x2c, 0)  # EDMA_ERR write-one-to-clear at startup
        self.set32(RX + 28, self.get(RX + 28) | 0x80)
        if self.incoming:
            packet = self.incoming.popleft()
            self.cpu.mem_write(dest, (struct.pack("<H", len(packet)) + packet).ljust(172, b"\0"))
            return
        frame = bytes(self.cpu.mem_read(src + 2, self.get(src, 2)))
        assert frame == wire(frame[2:])
        length = frame[2] + 128 * frame[3]
        if not length:
            if frame[4] == 1:
                self.incoming.append(wire(bytes([0, 0, 2, 3, 0, 0])))
                self.session = True
            return
        assert len(self.spi_pending) == frame[4] + 128 * frame[5]
        self.spi_pending.extend(frame[8:])
        if len(self.spi_pending) < length:
            return
        msg, self.spi_pending = self.spi_pending, bytearray()
        assert len(msg) == length and msg[1] == crc(msg[4:])
        self.incoming.append(wire(bytes([0, 0, 0, 0, frame[6], 0])))
        if msg[5] == 4:
            assert msg[4:8] == bytes([0, 4, 2, 0])
            assert length - 12 == int.from_bytes(msg[8:12], "little")
            self.responses.append(bytes(msg[12:]))

    def read_input(self, cpu, access, addr, size, value, data):
        super().read_input(cpu, access, addr, size, value, data)
        if addr == GPIO1+8 and not self.incoming:
            self.set32(addr, self.get(addr) | (1 << 10))

    def tick(self, cpu, access, addr, size, value, data):
        n = self.get(self.sym["C1_STATUS"] + 4)
        if not self.cycles:
            cpu.mem_map(SPI, 4096, 3)
        if n != self.loops:
            assert n == self.loops + 1
            self.loops = n
            self.cycles += 38_400_000
            if n == 15:
                self.incoming.extend(rmt(self.seq, 1, 6, b"\7\0"))
            # One request at a time. Several SPI polls are needed to deliver
            # all fragments and observe the final control ACK before the next.
            if n >= 18 and (n - 18) % 5 == 0:
                i = (n - 18) // 5
                assert len(self.responses) == i, ("missing/extra reply", i, self.responses)
                if i:
                    request, expected, sector, details = self.tests[i-1]
                    actual = self.responses[-1]
                    assert actual == expected, (request[:12].hex(), actual.hex(), expected.hex())
                    if sector is not None:
                        generation = sum(x << (7*k) for k, x in enumerate(actual[11:16]))
                        check_record(self.flash, sector, generation, details, request)
                if i == len(self.tests):
                    cpu.emu_stop()
                    return
                msg, _, self.allowed, self.details = self.tests[i]
                # Model the module forwarding raw MIDI chunks, not BLE timestamps.
                for offset in range(0, len(msg), 93):
                    self.seq += 1
                    part = msg[offset:offset+93]
                    self.incoming.extend(rmt(self.seq, 4, 2, struct.pack("<I", len(part)) + part))
        else:
            self.cycles += 60000
        self.set32(CYCLES, self.cycles & 0xffffffff)

    def check(self):
        assert self.session and len(self.responses) == len(self.tests)
        assert self.loops == 18 + 5 * len(self.tests)
        expected = []
        for _, _, sector, details in self.tests:
            if sector is not None:
                for copy in details:
                    at = detail_address(copy)
                    expected.append((0x20, at, 0))
                    expected.extend((2, at+i, 256) for i in reversed(range(0, 2048, 256)))
                expected.extend([(0x20, sector, 0), (2, sector+256, 256)])
                if details:
                    expected.extend([(2, sector+512, 256), (2, sector+768, 84)])
                else:
                    expected.append((2, sector+512, 250))
                expected.append((2, sector, 24))
        assert self.mutations == expected, self.mutations


class FaultPedal(BankPedal):
    def nor_write(self, *args):
        self.sfdp[0] = 0  # Invalid geometry. Reads still work.
        super().nor_write(*args)

    def button(self, n):
        if n in (33, 34):
            return SAVE  # Leave the confirmation page open.
        return super().button(n)


def last_bank(elf, original, first, second):
    """Upgrade the generation-9 OGE1 fixture, with bank 33 far above bit 15."""
    flash = original.copy()
    bank = bytearray(D5)
    for i in range(3):
        bank[i*52+27] = 70+i
    last = bytearray(bank[104:])
    last[27] = 49
    updated = bank[:104] + last
    BankPedal(elf, flash, [
        test(read(33), 9, status=2),
        test(write(33, ALL, 9, bank), 9, status=2),
        test(write(32, ALL, 9, bank), 10, sector=B, details=(192, 194, 196)),
        test(read(32), 10, bank),
        test(write(32, ALL, 10, bank), 10),
        test(write(32, 2, 9, last), 10, status=4),
        test(write(32, 2, 10, last), 11, sector=A, details=(197,)),
        test(read(32, 2), 11, last),
    ])
    assert flash[A+256:A+256+492] == original[A+256:A+256+492]
    assert flash[:A] == original[:A] and flash[JOURNAL_END:] == original[JOURNAL_END:]
    for copy in range(198):
        if copy not in (192, 194, 196, 197):
            at = detail_address(copy)
            assert flash[at:at+4096] == original[at:at+4096]
    BankPedal(elf, flash, [
        test(read(0), 11, first), test(read(1), 11, second), test(read(2), 11, DEFAULTS),
        test(read(32), 11, updated),
        test(select(32, 2, 11), 11, current=(32, 2)),
        test(read(LIVE), 11, updated, current=(32, 2)),
    ])
    print("PASS ARM BLE MIDI 33A..33C, last-sector rewrite, cold recall and preservation of banks 1..3")
    # Corrupt just the last reference in the newest payload. The older root
    # must still select a complete bank, including the first copy of 33C.
    flash[A+256+496+98] ^= 1
    BankPedal(elf, flash, [
        test(read(32), 10, bank),
        test(select(32, 2, 10), 10, current=(32, 2)),
        test(read(LIVE, 2), 10, bank[104:], current=(32, 2)),
    ])
    print("PASS damaged OGE2 root falls back to previous bank 33 and intact 33C")


def main():
    if not __debug__:
        raise SystemExit("Run without -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    parser.add_argument("application", type=Path)
    args = parser.parse_args()
    flash = image(args.application)
    legacy = bytearray(D5)
    legacy[10], legacy[36], legacy[48] = 41, 68, 64
    # A valid record in R1's separate area must neither replace the new
    # opening sounds nor be overwritten by R2's first or later saves.
    seed_odp3(flash, legacy, 0x400000)
    outside = sha256(flash[:A] + flash[B+4096:]).digest()
    BankPedal(args.elf, flash, [
        test(read(0), 0, PUNKY + CLEAN * 2),
        *(test(read(bank), 0, DEFAULTS) for bank in range(1, 33)),
    ])
    print("PASS ARM BLE MIDI default bank order, 1A Punky and 1B..33C Clean, R1 journal ignored")
    seed_odp3(flash, legacy, A)

    one = bytearray(D5[52:104])
    one[3], one[29], one[41] = 61, 38, 55
    one[14], one[15] = one[15], one[14]
    one[1] |= 8
    updated = legacy[:52] + one + legacy[104:]
    other = bytearray(D5)
    for i in range(3):
        other[52*i+10] = 60 + i
        other[52*i+36] = 40 + i
        other[52*i+48] = 20 + i
    invalid = bytearray(other)
    invalid[-1] = 101
    missing = bytearray(one)
    missing[26] = 99  # Unpopulated in the synthetic catalog, SNP enabled.
    damaged = bytearray(write(1, ALL, 8, other))
    damaged[12] ^= 1

    BankPedal(args.elf, flash, [
        test(read(0), 7, legacy),
        test(read(1), 7, DEFAULTS),
        test(write(0, 1, 7, one), 8, sector=B),
        test(write(0, 1, 8, one), 8),  # Identical payload must not wear flash.
        test(read(0, 1), 8, one),
        test(read(0), 8, updated),
        test(write(1, ALL, 8, other[:-1]), 8, status=1),
        test(write(LIVE, 1, 8, one), 8, status=2),
        test(write(1, ALL, 7, other), 8, status=4),
        test(damaged, 8, status=3),
        test(write(1, ALL, 8, invalid), 8, status=5),
        test(write(1, 0, 8, missing), 8, status=6),
        test(read(1), 8, DEFAULTS),
        test(write(1, ALL, 8, other), 9, sector=A),
        test(read(1), 9, other),
        test(select(1, 2, 9), 9, current=(1, 2)),
        test(read(LIVE), 9, other, current=(1, 2)),
    ])
    print("PASS ARM BLE MIDI ODP3 single patch and bank, globals preserved, volatile recall")
    print("PASS no WREN for unchanged content, bad length, target, CRC, stale generation, invalid data or empty SnapTone")
    BankPedal(args.elf, flash, [
        test(read(0), 9, updated), test(read(1), 9, other), test(read(2), 9, DEFAULTS),
        test(read(LIVE), 9, updated),
    ])
    print("PASS cold reboot preserves both BLE commits, third bank unchanged, volatile selection reset")
    last_bank(args.elf, flash, updated, other)
    flash[A+256+190] ^= 1
    FaultPedal(args.elf, flash, [
        test(read(0), 8, updated), test(read(1), 8, DEFAULTS),
        test(write(0, ALL, 8, other), 8, status=7),
        test(read(LIVE), 8, updated),
        test(write(0, ALL, 8, other), 8, status=8),
        test(read(0), 8, updated),
    ])
    assert sha256(flash[:A] + flash[B+4096:]).digest() == outside
    print("PASS damaged bank generation falls back to single-patch commit, all other NOR sectors unchanged")
    print("PASS invalid flash geometry and panel SAVE conflict leave live and stored patches unchanged")


if __name__ == "__main__":
    main()
