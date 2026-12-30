#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise MASTER in the real SAI interrupt with synthetic input on six slots.
Inspect both stereo DMA halves in the two processing paths. This checks
digital mute only. An analog route must be checked with physical headphones.
"""
import argparse
import math
from pathlib import Path
import struct

import unicorn as uc
from unicorn import arm_const as arm

from board import RX, TX
from nor import image
from verify import Performance

ADC, RETURN = 0x400c4000, 0x37ffc


class Mixer(Performance):
    def find(self, suffix):
        address, = (a for name, a in self.sym.items() if suffix in name)
        return address

    def tick(self, *args):
        if not hasattr(self, "poll"):
            # Capture the live receiver and calling convention in the foreground.
            self.poll = self.find("::gp180_input::Master>::poll")
            self.cpu.hook_add(uc.UC_HOOK_CODE, self.observe, begin=self.poll, end=self.poll)
        super().tick(*args)

    def observe(self, cpu, addr, size, data):
        self.master = cpu.reg_read(arm.UC_ARM_REG_R0)
        self.volume_arg = cpu.reg_read(arm.UC_ARM_REG_R2)

    def run_arm(self, entry, args=()):
        cpu = self.cpu
        for i, arg in enumerate(args):
            cpu.reg_write(arm.UC_ARM_REG_R0+i, arg)
        cpu.reg_write(arm.UC_ARM_REG_LR, RETURN | 1)
        cpu.emu_start(entry | 1, RETURN, count=5_000_000)
        assert cpu.reg_read(arm.UC_ARM_REG_PC) == RETURN
        cpu.context_restore(self.saved)

    def conversion(self, raw):
        self.ms += 2
        self.set32(ADC+0x20, 1)
        self.set32(ADC+0x24, raw)
        self.run_arm(self.poll, (self.master, self.ms, self.volume_arg))
        return self.get(self.volume, 1) if self.volume is not None else None

    def pot(self, raw):
        assert self.get(ADC) == 12
        vol = self.conversion(raw)
        # A fresh GP-180 profile selects external EXP on jack 1. Swing
        # ADC1_IN8 between both rails and prove it never drives MASTER.
        assert self.get(ADC) == 8
        assert self.conversion(4095 if self.ms & 4 else 0) == vol
        if self.get(ADC) == 14:
            # Cell sampling must never move the output level.
            assert self.conversion(2510) == vol
            self.cell_samples += 1
        assert self.get(ADC) == 12
        return vol

    def prepare(self):
        self.in_audio = True
        self.saved = self.cpu.context_save()
        self.ms = 10_000
        self.cell_samples = 0
        self.half = 0
        assert 0x20000000 <= self.master < 0x20008000
        self.set32(ADC+0x48, 0x21)
        self.set32(ADC+0x4c, 0)
        self.volume = None
        self.conversion(2048)  # calibration result
        # LTO may address the static Player directly rather than pass its
        # volume field in R2. Discover the byte read by the first MASTER poll.
        reads = set()
        player = self.find("::gp180_board::run::PLAYER")
        watch = self.cpu.hook_add(uc.UC_HOOK_MEM_READ,
            lambda cpu, kind, at, size, value, ctx: reads.add((at, size)),
            begin=player, end=self.sym["__eext"] - 1)
        self.conversion(2048)
        self.cpu.hook_del(watch)
        (self.volume, size), = reads
        assert size == 1 and self.get(self.volume, 1) == 35
        assert self.get(ADC) == 8 and self.conversion(2048) == 35
        assert self.get(ADC) == 14 and self.conversion(2450) == 35
        assert self.get(ADC) == 12
        self.irq = self.get(26*4)
        self.rx, self.tx = self.get(RX+16), self.get(TX)
        self.settings = self.find("::gp180_audio::SETTINGS")
        self.gain = self.find("::gp180_audio::GAIN")
        self.errors = self.find("::gp180_audio::ERRORS")
        # End the base fixture's stall, open the digital gate, leave BT at
        # maximum. Only the real IRQ writes DAC samples or changes the gain.
        self.cpu.mem_write(self.find("::gp180_audio::OPEN"), b"\1")
        self.set32(self.find("::gp180_audio::MIX"), 0x646432)
        self.input = bytearray()
        for i in range(64):
            x = int(60_000_000 * math.sin(2*math.pi*i/64))
            self.input += struct.pack("<6i", x, 20*x, 2*x, 10*x, 10*x, 5*x)

    def process(self, mode, volume):
        cpu, h = self.cpu, self.half
        self.half ^= 1
        self.set32(self.settings, mode | (volume << 17))
        cpu.mem_write(self.rx+1536*h, bytes(self.input))
        cpu.mem_write(RX+22, struct.pack("<H", 384*(1+h)))
        cpu.mem_write(TX+22, struct.pack("<H", 128*(1+h)))
        other = self.tx+512*(1-h)
        live = cpu.mem_read(other, 512)
        self.run_arm(self.irq)
        assert cpu.mem_read(other, 512) == live and not self.get(self.errors)
        stereo = struct.unpack("<128i", cpu.mem_read(self.tx+512*h, 512))
        gain, = struct.unpack("<f", cpu.mem_read(self.gain, 4))
        return gain, stereo

    def verify(self, bypass, slow):
        mode = 0x3f3 | (int(bypass) << 24)
        for _ in range(120):
            volume = self.pot(4095)
            gain, stereo = self.process(mode, volume)
        assert volume == 100 and 0.99 < gain <= 1.0
        for channel in (stereo[::2], stereo[1::2]):
            assert max(map(abs, channel)) > 100_000
        if slow:
            # Feed ADC1_IN12 through the real MASTER low-pass and deadband.
            levels = []
            for raw in [*range(4095, 0, -8), *([0]*64)]:
                value = self.pot(raw)
                assert value <= volume, (raw, value, volume)
                if not value:
                    break
                volume = value
                levels.append(value)
                gain, _ = self.process(mode, volume)
            assert value == 0 and len(set(levels)) > 50
        # The abrupt case goes straight from 100 to zero. In both cases
        # measure the 0.0004/sample saturation and require sustained zero.
        first = None
        for block in range(1, 65):
            previous = gain
            gain, stereo = self.process(mode, 0)
            assert abs(gain - max(0, previous - 64*0.0004)) < 3e-6
            if not gain:
                if first is None:
                    first = block
                else:
                    assert not any(stereo)
            if block >= 41:
                assert not any(stereo)
        assert first and first <= 40 and not any(self.cpu.mem_read(self.tx, 1024))
        assert slow or first == 40
        if slow:
            assert self.cell_samples > 1
        print(f"PASS {'bypass' if bypass else 'processed'}, "
              f"{'ADC sweep' if slow else '100 to 0 step'}, gain=0 in block {first}, "
              "both stereo DMA halves remain zero")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required. Run without -O.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    parser.add_argument("application", type=Path)
    args = parser.parse_args()
    mixer = Mixer(args.elf, image(args.application), None, reload=True)
    mixer.prepare()
    for original in (False, True):
        mixer.cpu.mem_write(mixer.find("::gp180_engine::AUX"), b"\0")
        mixer.cpu.mem_write(mixer.find("::gp180_engine::ORIGINAL"), bytes([original]))
        print("OpenGP150 DSP" if original else "D5 compatibility DSP")
        for bypass in (False, True):
            for slow in (False, True):
                mixer.verify(bypass, slow)
