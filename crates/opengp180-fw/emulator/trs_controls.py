#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Virtual GP-180 panel -> Jack 1 -> IRQ20 -> Player -> C1_STATUS.

Run this against an unstripped GP-180 ARM ELF. Only Unicorn memory is used.
No physical device, USB MIDI, audio stream, BLE or factory image is needed.
"""
import argparse
from collections import deque
from pathlib import Path
import struct

from board import Board, CCM, CPUID, CYCLES, GPIO2, MAGIC, MUX, arm, uc
from nor import ENCODERS, PARA
from trs import UART, STAT, DATA, RDRF, RETURN

GLOBAL, BACK = 1 << 12, 1 << 14
RX_ENABLE = (1 << 18) | (1 << 21)
JACK1 = 1 << 22
# A two-poll key press and at least two release polls include panel debounce.
KEYS = {6: GLOBAL, 13: PARA, 24: PARA, 30: PARA,
        36: BACK, 41: BACK, 46: BACK}
# GLOBAL -> category 2 -> row 5 -> EXP Menu -> K1 Jack 1 -> apply.
TURNS = {10: (0, 1), 11: (0, 1), **{n: (0, 1) for n in range(17, 22)}, 28: (1, 1)}
# Each entry gives (UART bytes, expected preset, expected bypass) on the
# following pass of the main loop. Send a stale IRQ in EXP as negative control.
PROBES = {
    3: (b'\xc0\x02', 0, False),
    52: (b'\xc0\x01', 1, False),
    54: (b'\xc0\x02', 2, False),
    56: (b'\xc0\x00', 0, False),
    58: (b'\xb0\x40\x7f', 0, True),
    60: (b'\xb0\x40\x00', 0, False),
}


class TrsControls(Board):
    def __init__(self, elf):
        self.fifo = deque()
        self.checked = set()
        self.fired = set()
        self.irq_enabled = False
        super().__init__(elf)

    def set32(self, addr, value):
        super().set32(addr, value)
        if addr == CPUID:
            # ISER and ICER are write-one-to-set/clear across multiple IRQs.
            self.nvic_hooks = [
                self.cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.nvic, begin=a, end=a)
                for a in (0xe000e100, 0xe000e180)
            ]

    def nvic(self, cpu, access, addr, size, value, data):
        if value & (1 << 20):
            self.irq_enabled = addr == 0xe000e100

    def button(self, n):
        return KEYS.get(n, KEYS.get(n-1, 0))

    def read_input(self, cpu, access, addr, size, value, data):
        if addr == GPIO2 + 8 and self.bits == 0:
            turn, steps = TURNS.get(len(self.scans), (0, 0))
            for index, latch in enumerate(ENCODERS):
                cpu.mem_write(latch, struct.pack("<h", steps*4 if index == turn else 0))
        super().read_input(cpu, access, addr, size, value, data)

    def uart_read(self, cpu, access, addr, size, value, data):
        assert size == 4 and addr in (STAT, DATA)
        if addr == STAT:
            self.set32(addr, RDRF if self.fifo else 0)
        else:
            self.set32(addr, self.fifo.popleft())

    def skip_delay(self, cpu, addr, size, data):
        # Yield to Board's interrupt dispatcher after C1_STATUS was published.
        magic, n = struct.unpack("<2I", cpu.mem_read(self.sym["C1_STATUS"], 8))
        if magic == MAGIC and n in PROBES and n not in self.fired:
            self.probe = n
            self.inject = True
            cpu.emu_stop()
        else:
            super().skip_delay(cpu, addr, size, data)

    def audio(self):
        # Board dispatches here when USB is off. Invoke only the UART vector.
        cpu = self.cpu
        n = self.probe
        if not self.fired:
            cpu.hook_add(uc.UC_HOOK_MEM_READ, self.uart_read, begin=STAT, end=DATA)
        self.fired.add(n)
        assert self.get(MUX+0xf0) == 0x12 and self.get(MUX+0x2e0) == 0x1b0b0
        assert self.get(CCM+0x7c) & (3 << 24) == 3 << 24
        assert self.get(GPIO2+4) & JACK1
        assert self.get(UART+0x10) == 0x1f000050  # 80 MHz / 32 / 80
        enabled = n != 3
        assert bool(self.pins & JACK1) == enabled, (n, hex(self.pins))
        assert self.get(UART+0x18) & RX_ENABLE == (RX_ENABLE if enabled else 0)
        irq = self.get(36*4)
        assert irq == self.sym["opengp180_fw::gp180_midi_in::irq"] | 1
        assert self.irq_enabled and cpu.reg_read(arm.UC_ARM_REG_PRIMASK) == 0
        saved = cpu.context_save()
        self.fifo.extend(PROBES[n][0])
        cpu.reg_write(arm.UC_ARM_REG_LR, RETURN | 1)
        cpu.emu_start(irq, RETURN, count=3000)
        assert cpu.reg_read(arm.UC_ARM_REG_PC) == RETURN and not self.fifo
        cpu.context_restore(saved)

    def tick(self, cpu, access, addr, size, value, data):
        magic, n, ms, raw, down, status, power, flags = struct.unpack(
            "<8I", cpu.mem_read(self.sym["C1_STATUS"], 32))
        if magic == MAGIC and n != self.loops:
            assert n == self.loops+1 and ms == (n-1)*64
            assert raw == self.button(n) and down == self.button(n-1)
            self.loops = n
            if n == 1:
                self.initial = status
            if n <= 52:
                # Stale data must not become a delayed PC when the jack flips.
                assert status == self.initial and status >> 16 == 0, (n, hex(status))
                if n <= 30 or n >= 36:
                    assert bool(self.pins & JACK1) == (n >= 36), (n, hex(self.pins))
            if n-1 in PROBES:
                packet, preset, bypass = PROBES[n-1]
                assert n-1 in self.fired
                assert status >> 16 == (preset | (int(bypass) << 8)), (n, hex(status))
                self.checked.add(n-1)
                source = "MIDI IN" if n-1 != 3 else "EXP stale IRQ"
                print(f"{source} {packet.hex(' ')} -> p.status {status:#010x}", flush=True)
            if n == 62:
                cpu.emu_stop()
        self.set32(CYCLES, (0xfff00000 + self.loops*38400000) & 0xffffffff)

    def check(self):
        assert self.checked == self.fired == set(PROBES)
        print("PASS virtual panel, Jack 1, IRQ20, PC 0/1/2, CC64 on/off and EXP isolation")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    TrsControls(parser.parse_args().elf)
