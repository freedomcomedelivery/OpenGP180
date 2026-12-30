# SPDX-License-Identifier: GPL-3.0-only
"""Test synchronized frame writes, timeouts and automatic recovery."""
from hashlib import sha256
import struct

from board import CYCLES, MAGIC, SPI, DMA, GPIO2, DC
import board
import nor as boot

LANDSCAPE = [(0, y, 25_600) for y in (0, 80, 160)]
NATIVE = [(0, 0, 56*240)] + [(0, gate, 88*240) for gate in (56, 144, 232)]
STEP = 4  # milliseconds per scan
TE_US = 25_500  # GP-180 measured ~39.25 Hz
MODE, GLOBAL, BACK = 1 << 15, 1 << 12, 1 << 14
TABS = (MODE,) * 5 + (GLOBAL, BACK)


class Panel(boot.Pedal):
    te_period_cycles = TE_US * 600

    def __init__(self, elf, flash, scenario, lcd_dir):
        self.scenario = scenario
        self.te_source = scenario != "no-te"
        self.pending_until = 0
        self.dropped = self.recovered = False
        self.started = []
        self.dividers = []
        self.stops_at = 700 if scenario == "te" else 100 if scenario == "no-te" else 500
        self.initial_error = False
        super().__init__(elf, flash, lcd_dir=lcd_dir)

    def button(self, n):
        index, phase = divmod(n - 40, 40)
        if self.scenario == "te" and self.lcd.native and 0 <= index < len(TABS) and phase < 6:
            return TABS[index]
        return 0

    def lcd_request(self, cpu, access, addr, size, value, data):
        if value and not self.lcd_dma:
            # The only pixels before the shared renderer starts are the
            # uniform pre-display clear. A failed startup skips the clear.
            expected = (0, 0) if self.initial_error else (320*240, 1)
            assert (self.lcd.pixels, len(self.lcd.colors)) == expected
        super().lcd_request(cpu, access, addr, size, value, data)

    def lcd_complete(self):
        # Round 16 serial clocks plus a PCS gap up to a whole poll.
        # Check that no subsequent command changes D/C early.
        assert self.pending_until == 0
        divider = (self.get(SPI+0x40) & 255) + 2
        assert divider in (4, 11), divider
        self.dividers.append(divider)
        self.started.append((self.loops, self.te_edges))
        if self.scenario == "stuck" and not self.dropped:
            self.dropped = True
            self.pending_until = -1
        else:
            ticks = self.lcd_dma[-1][3] * (16 * divider + 4)
            self.pending_until = self.loops + (ticks + STEP*132000 - 1) // (STEP*132000)

    def dma_control(self, cpu, access, addr, size, value, data):
        if addr == DMA+0x1a and value in (7, 0x40) and self.pending_until:
            assert self.pending_until == -1 and value == 7
            assert (self.loops-self.started[0][0])*STEP >= 96
            self.pending_until = 0
            self.recovered = True
        super().dma_control(cpu, access, addr, size, value, data)

    def read_spi(self, cpu, access, addr, size, value, data):
        if self.scenario == "startup" and not self.initial_error:
            self.initial_error = True
            self.set32(addr, 0x800)
            return
        super().read_spi(cpu, access, addr, size, value, data)

    def write_spi(self, *args):
        assert not self.pending_until, "SPI reused while LCD DMA active"
        super().write_spi(*args)

    def output(self, cpu, access, addr, size, value, data):
        if addr in (GPIO2+0x84, GPIO2+0x88) and value & DC:
            assert not self.pending_until, "D/C changed while LCD DMA active"
        super().output(cpu, access, addr, size, value, data)

    def tick(self, cpu, access, addr, size, value, data):
        magic, n, ms, raw, down, patch, power, flags = struct.unpack(
            "<8I", cpu.mem_read(self.sym["C1_STATUS"], 32))
        if magic == MAGIC and n != self.loops:
            assert n == self.loops + 1 and ms == (n-1)*STEP
            assert raw == self.button(n) and down == self.button(n-2) and power == 1
            self.loops = n
            if self.scenario == "lost" and n == 50:
                assert self.te_edges >= 4
                self.te_source = False
            if 0 < self.pending_until <= n:
                self.pending_until = 0
                super().lcd_complete()
            if n >= self.stops_at and not self.pending_until:
                assert flags & 1
                cpu.emu_stop()
        self.set32(CYCLES, self.loops*STEP*600000 & 0xffffffff)

    def check_scan(self, frames):
        # The board model decodes pixels instantly. Independently project
        # their actual DMA times from the trace at 132 MHz root, SCK /4.
        # MODE and GLOBAL must follow the current scan and precede the next.
        sweeps = 0
        for i, rect in enumerate(frames):
            if rect != NATIVE[0]:
                continue
            assert frames[i:i+4] == NATIVE
            sweeps += 1
            start = self.started[i][0] * STEP * 1000
            edge = start - start % TE_US
            assert start - edge < STEP * 1000
            for tile, (_, origin, words) in enumerate(NATIVE):
                at = self.started[i+tile][0] * STEP * 1000 - edge
                for line in range(words // 240):
                    gate = origin + line
                    # B2 specifies 12 front and 12 back porch lines.
                    read = TE_US * gate / (320 + 24)
                    line_us = 240 * (16 * 4 + 4) / 132
                    write = at + line * line_us
                    assert read <= write and write + line_us < read + TE_US, (i, gate, read, write)
        assert sweeps >= 5, sweeps
        print(f"PASS {sweeps} full sweeps, all native gate writes between modelled scans")

    def check(self):
        assert self.loops >= self.stops_at and not self.mutations
        assert self.lcd.left == 0 and self.te_polls > 0
        assert (self.te_edges > 0) == (self.scenario != "no-te")
        assert self.initial_error == (self.scenario == "startup")
        assert self.get(board.PWM + 0x188, 2) & 0x100
        if self.scenario in ("stuck", "lost"):
            assert self.lcd.ops.count(0x01) == 2 and self.lcd.ops.count(0x29) == 2
        if self.scenario == "te":
            assert self.lcd.ops.count(0x29) >= 2  # periodic reassertion
        assert self.te_clears > 0 and 0x35 in self.lcd.params and 0x44 in self.lcd.params
        assert 0x33 in self.lcd.params and 0x37 in self.lcd.params
        assert self.dropped == self.recovered == (self.scenario == "stuck")
        frames = [r[1:] for r in self.lcd_dma]
        frame = NATIVE if self.lcd.native else LANDSCAPE
        size = len(frame)
        assert frames[int(self.dropped):int(self.dropped)+size] == frame, frames[:8]
        if self.scenario == "lost":
            assert frames[size:2*size] == frame
        if self.scenario in ("lost", "stuck"):
            assert self.dividers[0] == 4 and self.dividers[-size:] == [11]*size
        else:
            assert self.dividers == [4]*len(frames)
            if self.scenario == "te" and self.lcd.native:
                self.check_scan(frames)
            else:
                assert frames == frame
        if self.scenario != "no-te":
            assert self.started[0][1] > 0
        else:
            assert self.started[0][0]*STEP >= (36 if self.lcd.native else 24)
        self.rgb = b"".join(self.lcd.rows)
        digest = sha256(self.rgb).hexdigest()[:12]
        if self.lcd_dir:
            self.lcd_dir.mkdir(parents=True, exist_ok=True)
            self.lcd.save(self.lcd_dir / f"lcd-{self.scenario}.png")
        print(f"PASS {self.scenario}, {len(frames)} DMA transfers, {self.te_edges} TE pulses, "
              f"first DMA at poll {self.started[0][0]}, last SCK {132//self.dividers[-1]} MHz, RGB {digest}",
              flush=True)
