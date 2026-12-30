#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Execute IRQ20 from an unstripped GP-180 ARM ELF against a model RX FIFO.

Offline only. This checks the actual vector, data path and overrun recovery.
It does not measure the physical jack, the baud rate or external wiring.
"""
import argparse
from collections import deque
from pathlib import Path
import struct

from board import arm, symbols, uc

UART = 0x40184000
STAT, DATA, FIFO = UART + 0x14, UART + 0x1c, UART + 0x28
RDRF, OR, RXFLUSH = 1 << 21, 1 << 19, 1 << 14
RETURN = (224 << 10) - 4


def check(elf):
    sym = symbols(elf)
    image = elf.read_bytes()
    assert image.startswith(b"\x7fELF\x01\x01")
    cpu = uc.Uc(uc.UC_ARCH_ARM, uc.UC_MODE_MCLASS | uc.UC_MODE_THUMB)
    cpu.ctl_set_cpu_model(arm.UC_CPU_ARM_CORTEX_M7)
    cpu.mem_map(0, 224 << 10, uc.UC_PROT_READ | uc.UC_PROT_EXEC)
    cpu.mem_map(0x20000000, 32 << 10, uc.UC_PROT_READ | uc.UC_PROT_WRITE)
    cpu.mem_map(UART, 4096, uc.UC_PROT_READ | uc.UC_PROT_WRITE)
    ph, = struct.unpack_from("<I", image, 28)
    stride, count = struct.unpack_from("<HH", image, 42)
    for i in range(count):
        kind, off, addr, _, size = struct.unpack_from("<5I", image, ph + i * stride)
        if kind == 1 and size and addr < RETURN:
            cpu.mem_write(addr, image[off:off + size])
    sp, = struct.unpack("<I", cpu.mem_read(0, 4))
    irq, = struct.unpack("<I", cpu.mem_read((16 + 20) * 4, 4))
    assert irq == sym["opengp180_fw::gp180_midi_in::irq"] | 1
    queue = sym["opengp180_fw::gp180_midi_in::RX"]
    fifo = deque()
    errors = 0
    flushes = 0

    def registers(m, access, addr, size, value, data):
        nonlocal errors, flushes
        assert size == 4
        if access == uc.UC_MEM_READ:
            assert addr in (STAT, DATA)
            v = (errors | (RDRF if fifo else 0)) if addr == STAT else fifo.popleft()
            m.mem_write(addr, struct.pack("<I", v))
        elif addr == STAT:
            errors &= ~value
        elif addr == FIFO and value & RXFLUSH:
            fifo.clear()
            flushes += 1
        else:
            raise AssertionError(f"unexpected UART write {addr:#x} = {value:#x}")

    cpu.hook_add(uc.UC_HOOK_MEM_READ | uc.UC_HOOK_MEM_WRITE, registers,
                 begin=UART, end=UART + 0xff)

    def interrupt(payload):
        assert len(payload) <= 4
        fifo.extend(payload)
        cpu.reg_write(arm.UC_ARM_REG_SP, sp)
        cpu.reg_write(arm.UC_ARM_REG_LR, RETURN | 1)
        cpu.emu_start(irq, RETURN, count=3000)
        assert cpu.reg_read(arm.UC_ARM_REG_PC) == RETURN
        assert cpu.reg_read(arm.UC_ARM_REG_SP) == sp and not fifo

    stream = bytes([0xb0, 48, 127, 0xf8, 48, 0, 0xc1, 3]) * 7
    for i in range(0, len(stream), 4):
        interrupt(stream[i:i + 4])
    # Search the queue for the stream without assuming Rust field offsets.
    assert stream in cpu.mem_read(queue, 256) and flushes == 0
    errors = OR
    interrupt([0xb0, 7])
    assert not errors and flushes == 1
    interrupt([25, 0xf8, 0xc0, 1])
    assert stream + bytes([0xf8, 0xc0, 1]) in cpu.mem_read(queue, 256)
    print(f"PASS TRS IRQ20 at {irq:#x}, {len(stream)} bytes, overrun, clock and PC recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    check(parser.parse_args().elf)
