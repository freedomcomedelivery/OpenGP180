#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise the real GP-180 ADC sequencer and battery telemetry without a pedal."""
import struct
import sys
from pathlib import Path

from board import CYCLES
from nor import image
from suite import INFO, Suite

ADC, TELEMETRY, DIAG = 0x400c4000, 0x330f1, 0x330eb


class Battery(Suite):
    max_loops = 220
    cell = 2425
    samples = 0

    def tick(self, *args):
        # Advance time by 25 ms per poll. The foreground starts each conversion.
        self.set32(CYCLES, (0xfff00000 + self.loops * 15_000_000) & 0xffffffff)
        self.set32(ADC+0x48, 0x21)
        self.set32(ADC+0x4c, 0)
        channel = self.get(ADC)
        if channel == 14:
            self.samples += 1
        self.set32(ADC+0x24, {12: 0, 8: 320, 14: self.cell}.get(channel, 0))
        self.set32(ADC+0x20, 1)

    def session(self):
        assert b"OpenGP180-FW-R51" in (yield from self.command(INFO, b""))
        assert (yield from self.command(TELEMETRY, b""))[36] == 255
        for _ in range(96):
            yield None
        status = yield from self.command(TELEMETRY, b"")
        detail = yield from self.command(DIAG, b"")
        assert 0 < status[36] < 100 and not status[24] & 8, status
        assert len(detail) == 81 and detail[11] == status[36]
        raw, mv = struct.unpack_from("<HH", detail, 18)
        assert raw == self.cell and mv == round(raw * 3300 * 1.96 / 4095)
        assert self.samples >= 16
        print(f"PASS ADC1_IN14 {raw} -> {mv} mV -> {status[36]}% over USB")
        self.cell = 4095
        for _ in range(48):
            yield None
        unknown = yield from self.command(TELEMETRY, b"")
        assert unknown[36] == 255 and not unknown[24] & 8
        print("PASS invalid voltage expires without reporting empty or full")

    def check(self):
        assert self.done and not self.mutations


if __name__ == "__main__":
    assert __debug__
    Battery(Path(sys.argv[1]), image(Path(sys.argv[2])))
