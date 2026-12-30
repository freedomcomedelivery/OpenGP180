#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""GP-180 ARM test. Drive real USB IRQ113 and the emulated physical C pin."""
import struct
import sys
from pathlib import Path

from suite import NAME, OPEN, SAVE, TARGET, Suite, image, sysex

STOMP, MAP, DIAG, GLOBAL, CTRL = 0x330e8, 0x330e9, 0x330ef, 0x330f3, 0x330f6
C = 1 << 19
DELAY = 0x84 + 8*0x44


class MidiAssignments(Suite):
    keys = 0
    expected_feedback = None

    def drain(self):
        if self.expected_feedback is not None:
            dtd, buf, size = self.endpoint(7)
            assert size == 4
            assert bytes(self.cpu.mem_read(buf, 4)) == self.expected_feedback
            self.expected_feedback = None
            self.set32(dtd+4, 0)
            self.interrupt(1 << 19)
        return super().drain()


    def button(self, _index):
        return self.keys

    def short(self, status, first, second=0):
        packet = bytes([status >> 4, status, first, second])
        dtd, buf, size = self.endpoint(6)
        self.cpu.mem_write(buf, packet)
        self.set32(dtd+4, (size-len(packet)) << 16)
        self.interrupt(1 << 3)
        assert not (yield None)

    def settle(self, keys):
        self.keys = keys
        for _ in range(6):
            assert not (yield None)

    def session(self):
        reply = yield sysex(bytes([0, 0, 1, 2, 0, 0]))
        assert reply == [sysex(bytes([0, 0, 2, 2, 0, 0]))]
        assert (yield from self.command(OPEN, b"")) == bytes.fromhex("7010080001000000")
        # Keep timing independent of USB host loopback. No outgoing short
        # messages should be sent with MIDI TX feedback disabled.
        g = bytearray((yield from self.command(GLOBAL, b"\0")))
        if self.expected is None:
            g[8:10] = bytes([2, 1])       # MIDI channel 2, USB only
            g[13] = 1                     # custom profile
            g[35] = 0                     # disable TX feedback
            expect = bytes(g)
            g[0] = 15                     # non-MIDI fields must be ignored
            assert (yield from self.command(GLOBAL, b"\1" + g)) == expect
        assert g[8:10] == bytes([2, 1]) and g[13] == 1 and g[35] == 0
        original = yield from self.read(1)
        assert original[44:49] == b"Punky"
        initial_ctrl = yield from self.command(CTRL, b"\0")
        initial_stomps = yield from self.command(STOMP, b"\0")
        initial_maps = yield from self.command(MAP, b"\0")
        # Wrong channel and out-of-range Program Changes cannot switch slots.
        yield from self.short(0xc0, 98)
        yield from self.short(0xc1, 99)
        assert (yield from self.read()) == original
        yield from self.short(0xc1, 98)
        target = yield from self.read()
        assert target[4:6] == struct.pack("<H", TARGET)

        if self.expected is None:
            cm = bytearray(initial_ctrl)
            cm[10], cm[12] = 12, 4         # EXP 2 minimum, CTRL 1 = drums
            assert (yield from self.command(CTRL, b"\1" + cm)) == cm
            # Map 12 listens on its own channel even with MIDI Ch = 2.
            armed = yield from self.command(MAP, bytes([3, 2, 11, 0xfe, 0]))
            assert armed[:4] == bytes([2, 11, 0xfe, 0])
            yield from self.short(0xb4, 101, 23)
            maps = yield from self.command(MAP, b"\0")
            assert maps[:7] == bytes([3, 11, 0xfe, 0, 5, 101, 0x20])
            assert maps[-12:-7] == bytes([1, 101, 255, 5, 0xfe])
            # C shares stomp 2. Learn a note trigger for a momentary delay.
            third = bytearray(initial_stomps[41:61])
            third[4:6] = bytes([1, 5])
            third[8:10] = bytes([1, 8])
            yield from self.command(STOMP, bytes([1, 2]) + third)
            yield from self.command(STOMP, bytes([3, 1]))
            yield from self.command(MAP, bytes([3, 1, 2]))
            yield from self.short(0x91, 42, 100)
            diag = yield from self.command(DIAG, b"\0")
            assert diag[29:36] == bytes([3, 2, 0, 0, 2, 42, 0x14])
            stomps = yield from self.command(STOMP, b"\0")
            assert stomps[41:47] == bytes([1, 2, 2, 42, 1, 5])
            assert not self.mutations
            self.writable = True
            yield from self.command(SAVE, struct.pack("<IHH", 0x181020, TARGET, 0) + NAME, ack=True)
            self.writable = False
            self.result = bytes(cm), stomps, maps[8:]
        else:
            assert target[44:60] == NAME
            cm, stomps, maps = self.expected
            assert (yield from self.command(CTRL, b"\0")) == cm
            assert (yield from self.command(STOMP, b"\0")) == stomps
            assert (yield from self.command(MAP, b"\0")) == bytes(8) + maps

        yield from self.short(0xb4, 101, 0)
        assert (yield from self.command(GLOBAL, b"\0"))[1] == 0
        yield from self.short(0xb4, 101, 127)
        assert (yield from self.command(GLOBAL, b"\0"))[1] == 100
        yield from self.short(0x91, 42, 112)
        assert (yield from self.read())[DELAY] == 1
        yield from self.short(0x81, 42, 0)
        assert (yield from self.read())[DELAY] == 0
        yield from self.settle(C)
        assert (yield from self.read())[DELAY] == 1
        yield from self.settle(0)
        assert (yield from self.read())[DELAY] == 0
        # Restore TX and verify the feedback is a short EP3 IN event with
        # the incoming channel and the actual selected slot, not a SysEx.
        g = bytearray((yield from self.command(GLOBAL, b"\0")))
        g[35] = 1
        assert (yield from self.command(GLOBAL, b"\1" + g))[35] == 1
        self.expected_feedback = bytes([0x0c, 0xc1, 0, 0])
        yield from self.short(0xc1, 0)
        assert self.expected_feedback is None
        assert (yield from self.read()) == original
        assert (yield from self.command(CTRL, b"\0")) == initial_ctrl
        assert (yield from self.command(STOMP, b"\0"))[1:] == initial_stomps[1:]
        assert (yield from self.command(MAP, b"\0"))[8:] == initial_maps[8:]


def run(elf, app):
    flash = image(app)
    live = MidiAssignments(elf, flash)
    cold = MidiAssignments(elf, flash, live.result)
    print("PASS USB IRQ113 MIDI Learn CC and Note, C momentary, PC filter and feedback, "
          "33C CTRL/stomp/maps cold boot and unaffected 1A, "
          f"minimum untouched DTCM stack prefix {min(live.remaining, cold.remaining)} B")


if __name__ == "__main__":
    run(*map(Path, sys.argv[1:]))
