#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise USB Suite against the GP-180 ARM ELF, IRQ113 and synthetic NOR."""
from pathlib import Path
import struct
import sys

from bank import crc, wire
from board import arm, CYCLES, MAGIC, USB
from nor import DETAIL_BASE, JOURNAL, Pedal, image

OPEN, READ, SCENES, APPLY, SAVE = 0x11070, 0x33011, 0x330e5, 0x330df, 0x11020
INFO, NAMES, PARAM = 0x330f0, 0x330e7, 0x33033
TARGET = 99  # 33C
DETAIL = DETAIL_BASE + (TARGET - 1) * 8192
NAME = b"Suite 33C".ljust(16, b"\0")


def sysex(data):
    return b"\xf0" + wire(data) + b"\xf7"


def frames(sub, cmd, body, tag):
    """Same framing as src/protocol.rs, including both CRCs and 120-byte chunks."""
    inner = bytes([sub, cmd >> 16]) + struct.pack("<H", cmd & 65535) + body
    msg = struct.pack("<BBH", 1, crc(inner), len(inner)) + inner
    for offset in range(0, len(msg), 120):
        header = bytes([len(msg) % 128, len(msg) // 128, offset % 128,
                        offset // 128, tag, offset // 120])
        yield sysex(header + bytes(n for b in msg[offset:offset+120] for n in (b >> 4, b & 15)))


def midi(frame):
    packets = bytearray()
    for i in range(0, len(frame), 3):
        b = frame[i:i+3]
        packets.append(4 if i+3 < len(frame) else 4+len(b))
        packets.extend(b.ljust(3, b"\0"))
    return bytes(packets)


class Suite(Pedal):
    max_loops = 250
    def __init__(self, elf, flash, expected=None):
        self.expected = expected
        self.writable = self.done = False
        self.tag = 0
        self.steps = self.session()
        super().__init__(elf, flash, usb=True)

    def write_sector(self, op, at):
        assert self.writable and self.expected is None, ("unexpected NOR write", op, at)
        assert op == 6 or (at & ~4095) in (JOURNAL[0], DETAIL), hex(at)
        return at & ~4095

    def tick(self, cpu, access, addr, size, value, data):
        self.set32(CYCLES, (0xfff00000 + self.loops*2400000) & 0xffffffff)

    def skip_delay(self, cpu, addr, size, data):
        # End of each real foreground poll. Deliver host traffic between polls.
        status = self.sym["C1_STATUS"]
        if self.get(status) == MAGIC and self.get(status+4) == self.loops+1:
            self.loops += 1
            assert self.loops < self.max_loops
            self.inject = not self.done
            cpu.emu_stop()
        else:
            cpu.reg_write(arm.UC_ARM_REG_PC, cpu.reg_read(arm.UC_ARM_REG_LR))

    def interrupt(self, complete):
        saved = self.cpu.context_save()
        self.set32(USB + 0x144, 1)
        self.set32(USB + 0x1bc, complete)
        self.cpu.reg_write(arm.UC_ARM_REG_LR, 0x37ffd)
        self.cpu.emu_start(self.get(129*4), 0x37ffc, count=150_000)
        assert self.cpu.reg_read(arm.UC_ARM_REG_PC) == 0x37ffc
        self.cpu.context_restore(saved)
        for off in (0x144, 0x1ac, 0x1bc, 0x1b0, 0x1b4):
            self.set32(USB + off, 0)

    def drain(self):
        # EP3 IN can split one SysEx or concatenate multiple frames.
        events = bytearray()
        for _ in range(40):
            dtd = self.get(self.get(USB + 0x158) + 64*7 + 8)
            if not self.get(dtd+4) & 128:
                break
            dtd, buf, size = self.endpoint(7)
            assert 0 < size <= 512 and size % 4 == 0
            events.extend(self.cpu.mem_read(buf, size))
            self.set32(dtd+4, 0)
            self.interrupt(1 << 19)
        else:
            raise AssertionError("EP3 IN did not drain")
        replies, buf = [], bytearray()
        for cin, a, b, c in struct.iter_unpack("4B", events):
            assert 4 <= cin <= 7
            buf.extend(bytes([a, b, c])[:3 if cin == 4 else cin-4])
            if cin != 4:
                assert buf[0] == 0xf0 and buf[-1] == 0xf7
                replies.append(bytes(buf))
                buf.clear()
        assert not buf
        return replies

    def enumerate_usb(self):
        if self.loops == 1:
            super().enumerate_usb()
            return
        replies = self.drain()
        try:
            if self.loops == 2:
                # The shared enumeration fixture submits a legacy status query.
                assert len(replies) == 1 and replies[0][:5] == b"\xf0\x7dGP\x02"
                request = next(self.steps)
            else:
                request = self.steps.send(replies)
        except StopIteration:
            self.done = True
            return
        if request:
            packet = midi(request)
            dtd, buf, size = self.endpoint(6)
            assert len(packet) <= size
            self.cpu.mem_write(buf, packet)
            self.set32(dtd+4, (size-len(packet)) << 16)
            self.interrupt(1 << 3)

    def command(self, cmd, body, ack=None):
        self.tag += 1
        for frame in frames(3 if ack is None else 0, cmd, body, self.tag):
            replies = yield frame
            if len(frame) > 128:
                assert not replies
                replies = yield None
        assert replies, ("no response", hex(cmd), self.loops)
        if ack is not None:
            assert replies == [sysex(bytes([0, 0, 0, int(not ack), self.tag, 0]))], replies
            return
        data = bytearray()
        for reply in replies:
            assert all(n < 16 for n in reply[9:-1])
            data.extend(hi*16 + lo for hi, lo in struct.iter_unpack("BB", reply[9:-1]))
        payload = bytes(data[8:])
        assert replies == list(frames(3, cmd, payload, self.tag)), (hex(cmd), len(replies))
        return payload

    def read(self, slot=None):
        body = struct.pack("<IHB", 0x23011, slot or 65535, int(slot is None))
        raw = yield from self.command(READ, body)
        assert len(raw) == 1128 and raw[12:14] == b"\0\x18"
        if slot:
            assert raw[4:6] == struct.pack("<H", slot)
        return raw

    def session(self):
        reply = yield sysex(bytes([0, 0, 1, 2, 0, 0]))
        assert reply == [sysex(bytes([0, 0, 2, 2, 0, 0]))]
        assert (yield from self.command(OPEN, b"")) == bytes.fromhex("7010080001000000")
        info = yield from self.command(INFO, b"")
        assert len(info) == 76 and info[:4] == b"OGPF" and b"OpenGP180-FW" in info
        punky = yield from self.read(1)
        assert punky[44:49] == b"Punky"
        scenes = yield from self.command(SCENES, b"\0")
        assert len(scenes) == 580
        names = [punky[44:60]] + [b"OpenGP150 Bank".ljust(16, b"\0")] * 98
        if self.expected is not None:
            names[-1] = NAME
        for start in range(1, 100, 16):
            page = yield from self.command(NAMES, bytes([start, 16]))
            chunk = names[start-1:start+15]
            assert page == bytes([start, len(chunk), 99, 1]) + b"".join(chunk)
        dest = yield from self.read(TARGET)
        if self.expected is not None:
            saved = yield from self.command(SCENES, b"\0")
            assert (punky, dest, saved) == self.expected
            return
        assert dest[44:58] == b"OpenGP150 Bank"
        # Reject stale target and verify the live sound before a valid upload.
        yield from self.command(APPLY, punky + scenes, ack=False)
        assert (yield from self.read()) == dest
        target = punky[:4] + dest[4:6] + punky[6:]
        yield from self.command(APPLY, target + scenes, ack=True)
        assert (yield from self.read()) == target
        assert (yield from self.command(SCENES, b"\0")) == scenes
        # A parameter outside the D5 projection. Match build_fx_param endianness.
        amp = 0x84 + 4 * 0x44
        at = amp + 8 + 7 * 4
        assert struct.unpack_from("<f", target, at) == (70.,)
        body = struct.pack("<I", 0x103033) + target[amp+4:amp+8][::-1]
        yield from self.command(PARAM, body + struct.pack("<fBBxx", 42., 4, 7), ack=True)
        target = target[:at] + struct.pack("<f", 42.) + target[at+4:]
        assert (yield from self.read()) == target
        assert not self.mutations
        self.writable = True
        yield from self.command(SAVE, struct.pack("<IHH", 0x181020, TARGET, 0) + NAME, ack=True)
        self.writable = False
        self.result = punky, target[:44] + NAME + target[60:], scenes
        assert (yield from self.read()) == self.result[1]

    def check(self):
        assert self.done
        base = self.sym["__ebss"]
        stack = self.cpu.mem_read(base, 0x20008000-base)
        self.remaining = len(stack) - len(stack.lstrip(b"\xa5"))
        if self.expected is None:
            assert [at for op, at, _ in self.mutations if op == 0x20] == [DETAIL, JOURNAL[0]]
        else:
            assert not self.mutations


def run(elf, app):
    flash = image(app)
    first = Suite(elf, flash)
    cold = Suite(elf, flash, first.result)
    print("PASS USB Suite IRQ113, 99 names, 1A to 33C, stale-slot rejection, APPLY, PARAM, SAVE, "
          "cold read 1128+580 bytes, unchanged 1A, "
          f"minimum untouched DTCM stack prefix {min(first.remaining, cold.remaining)} B")


if __name__ == "__main__":
    run(*map(Path, sys.argv[1:]))
