# SPDX-License-Identifier: GPL-3.0-only
"""Cortex-M7, USB, SAI and SPI fixtures. All addresses belong to Unicorn."""
from functools import cache
import math
from pathlib import Path
import struct
import subprocess
import zlib

import unicorn as uc
from unicorn import arm_const as arm

M7, CPUID, CYCLES = 0x411fc271, 0xe000ed00, 0xe0001004
GPIO1, GPIO2, MUX = 0x401b8000, 0x401bc000, 0x401f8000
GPIO3, USB, SAI = 0x401c0000, 0x402e0000, 0x40384000
DMA, DMAMUX = 0x400e8000, 0x400ec000
LCD_TCD = DMA + 0x1000 + 7 * 32
TE = 1 << 9
RX, TX = DMA + 0x1000 + 10 * 32, DMA + 0x1000 + 26 * 32
CCM, PLL, SPI, PWM = 0x400fc000, 0x400d8000, 0x403a0000, 0x403e0000
DC, RESET, CLK, LATCH, DIRECT, LOAD, MISO, MOSI = (1 << i for i in (1, 7, 11, 14, 15, 21, 24, 25))
MUTES = (1 << 13) | (1 << 10)
JACKS = (1 << 4) | (1 << 22)
BOOST = 1 << 27
DIGITAL_ROUTE = 1 << 12
OUTPUTS = JACKS | BOOST | DIGITAL_ROUTE | (1 << 5) | DC | RESET | CLK | LATCH | DIRECT | LOAD | MOSI | MUTES
MAGIC = int.from_bytes(b"OGC1", "little")
@cache
def symbols(elf):
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    version = subprocess.check_output(["rustc", "-Vv"], text=True)
    host = next(s.split()[1] for s in version.splitlines() if s.startswith("host:"))
    nm = sysroot / "lib/rustlib" / host / "bin/llvm-nm"
    table = subprocess.check_output([nm, "--defined-only", "-C", elf], text=True)
    return {name: int(addr, 16) for addr, _, name in
            (line.split(None, 2) for line in table.splitlines() if line.strip())}


class Display:
    """Decode LCD address windows and require exactly one RGB565 word per pixel."""

    def __init__(self):
        self.ops = []
        self.args = bytearray()
        self.bounds = {}
        self.left = self.pixels = self.tcr = 0
        self.colors = set()
        self.origin = {}
        self.params = {}
        self.rows = [bytearray(320 * 3) for _ in range(240)]
        self.native = None

    def save(self, file):
        """Export the RGB565 stream decoded from the executable, without overlays."""
        def chunk(tag, data):
            return (struct.pack(">I", len(data)) + tag + data
                    + struct.pack(">I", zlib.crc32(tag + data)))
        ihdr = struct.pack(">2I5B", 320, 240, 8, 2, 0, 0, 0)
        raw = b"".join(b"\0" + row for row in self.rows)
        file.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
                         + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))

    def send(self, data, value):
        if self.tcr == 0x8000f:
            assert data and self.ops[-1] == 0x2c and self.left > 0 and value <= 0xffff
            self.colors.add(value)
            # gp180_lcd serializes each source RGB565 color using swap_bytes.
            # Preview the source palette. The physical wire order, inversion
            # and RGB/BGR panel configuration need hardware confirmation.
            value = ((value & 255) << 8) | (value >> 8)
            row, col = divmod(self.bounds[0x2a] * self.bounds[0x2b] - self.left, self.bounds[0x2a])
            col += self.origin[0x2a]
            row += self.origin[0x2b]
            # Physical gate, source = (x,239-y) in landscape. Both modes
            # mirror the source (MX). Only the old stream exchanges axes.
            x, y = (row, col) if self.native else (col, row)
            self.rows[y][3*x:3*x+3] = bytes((
                (value >> 11) * 255 // 31,
                ((value >> 5) & 63) * 255 // 63,
                (value & 31) * 255 // 31))
            self.left -= 1
            self.pixels += 1
            return
        assert self.tcr == 0x80007 and value <= 255 and self.left == 0
        if data:
            self.args.append(value)
            return
        prev = self.ops[-1] if self.ops else None
        if prev == 0x36:
            assert self.args in (b"\x40", b"\x60")
            native = self.args == b"\x40"
            assert self.native is None or self.native == native
            self.native = native
        if prev in (0x2a, 0x2b):
            start, end = struct.unpack(">HH", self.args)
            assert self.native is not None
            assert start <= end < (320 if (prev == 0x2b) == self.native else 240)
            self.origin[prev] = start
            self.bounds[prev] = end + 1 - start
        if prev is not None:
            self.params[prev] = bytes(self.args)
        # A landscape panel maps the physical 320 scan lines to display x.
        fixed = {0x3a: b"\x55", 0x35: b"\0", 0x44: b"\0\0",
                 0x33: bytes.fromhex("00 00 01 40 00 00"), 0x37: b"\0\0"}
        if prev in fixed:
            assert self.args == fixed[prev], (hex(prev), self.args.hex())
        if value == 0x2c:
            assert self.ops[-2:] == [0x2a, 0x2b]
            self.left = self.bounds[0x2a] * self.bounds[0x2b]
            if self.pixels == 0:
                # A failed first command skips the first panel clear. After
                # recovery the display-on update starts with one DMA tile.
                tile = 240*56 if self.native else 320*80
                assert self.left == (tile if 0x29 in self.ops else 320*240)
                assert self.origin[0x2a] == self.origin[0x2b] == 0
        self.args.clear()
        self.ops.append(value)


class Board:
    sustained = False
    te_source = True
    te_period_cycles = 10_000_000

    def __init__(self, elf, core=M7, spi_ready=True, codec=False, usb=False, lcd_dir=None, reconnect=False):
        self.reconnect = reconnect
        self.lcd_dma = []
        self.dma_errors = 0
        self.lcd_clean = set()
        self.te_edges = self.te_polls = self.te_clears = 0
        self.te_pending = False
        self.te_epoch = None
        self.lcd_dir = lcd_dir
        self.sym = symbols(elf)
        self.e1 = "__end_itcm" in self.sym and "__eimage" in self.sym
        self.codec = codec
        self.usb = usb
        self.inject = False
        self.spi_ready = spi_ready
        self.lcd = Display()
        self.pins = self.bits = self.reads = self.tx = self.raw = 0
        self.scans = []
        self.loops = 0
        self.loading = False
        cpu = self.cpu = uc.Uc(uc.UC_ARCH_ARM, uc.UC_MODE_MCLASS | uc.UC_MODE_THUMB)
        cpu.ctl_set_cpu_model(arm.UC_CPU_ARM_CORTEX_M7)
        cpu.mem_map(0, 224 << 10, uc.UC_PROT_READ | uc.UC_PROT_EXEC)
        cpu.mem_map(0x20000000, 32 << 10, 3)
        cpu.mem_write(0x20000000, b"\xa5" * (32 << 10))
        cpu.mem_map(0xe000e000, 4096, 3)
        self.set32(CPUID, core)
        self.set32(0xe000ed08, 0x20000000)
        self.set32(0xe000e010, 7)
        image = elf.read_bytes()
        assert image.startswith(b"\x7fELF\x01\x01")
        assert self.e1, "Expected an unstripped GP-180 ELF"
        cpu.mem_map(0x80000000, 3 << 20, uc.UC_PROT_ALL)
        cpu.mem_map(0x80400000, 28 << 20, 3)
        first, end = self.sym["__sext"], self.sym["__eext"]
        assert 0x80400000 <= first < end <= 0x82000000
        cpu.mem_write(first, b"\xa5" * (end - first))
        ph, = struct.unpack_from("<I", image, 28)
        count, = struct.unpack_from("<H", image, 44)
        for i in range(count):
            kind, off, vaddr, dest, size = struct.unpack_from("<5I", image, ph + i * 32)
            if kind == 1 and size:
                assert off + size <= len(image)
                if dest >= 0x80000000:
                    assert dest + size <= self.sym["__eimage"] <= 0x80300000
                    assert vaddr == dest or (vaddr == 0x20000000 and dest == self.sym["__sidata"])
                else:
                    assert vaddr == dest and dest + size <= 224 << 10
                cpu.mem_write(dest, image[off:off + size])
        tail = self.sym["__end_itcm"]
        first = bytes(cpu.mem_read(0, tail))
        assert b"OpenGP180-StageE1-ITCM" in first and tail + 12 <= 224 << 10
        second = bytes(cpu.mem_read(0x80000000, self.sym["__eimage"] - 0x80000000))
        trailer = struct.pack("<4sII", b"S2C1", len(second), zlib.crc32(second))
        if hasattr(self, "flash"):
            payload = first + trailer + second
            assert self.flash[0x38028:0x38028+len(payload)] == payload, "ELF/application mismatch"
        cpu.mem_write(tail, trailer)
        if getattr(self, "reload", False):
            cpu.mem_write(0x80000000, b"\xa5" * len(second))
        sp, pc = struct.unpack("<2I", cpu.mem_read(0, 8))
        assert sp == 0x20008000 and pc & 1 and pc == self.sym["Reset_Handler"] | 1
        cpu.reg_write(arm.UC_ARM_REG_SP, sp)
        cpu.hook_add(uc.UC_HOOK_INSN_INVALID, self.yield_hint)
        if core == M7:
            cpu.mem_map(0x20200000, 512 << 10, 3)
            cpu.mem_write(0x20200000, b"\xa5" * (512 << 10))
            assert self.sym["__s_dma"] == 0x20200000 and self.sym["__e_dma"] <= 0x20204000
            assert self.sym["__s_ram"] == 0x20204000 and self.sym["__e_ram"] <= 0x20280000
            for page in (GPIO1, GPIO2, GPIO3, CCM, MUX, SPI, PWM, CYCLES & ~4095, SAI,
                         USB, 0x40184000, 0x40194000, 0x400c4000, 0x400ac000, DMAMUX, 0x403bc000):
                cpu.mem_map(page, 4096, 3)
            for page in (0x400b8000, 0x400bc000, 0x400d0000, 0x40084000, 0x401ec000):
                cpu.mem_map(page, 4096, 3)
            cpu.mem_map(0x402a8000, 4096, 3)
            self.set32(0x402a8000, 1)  # unavailable NOR, SWRESET stuck high
            cpu.mem_map(PLL, 8192, 3)
            cpu.mem_map(DMA, 8192, 3)
            cpu.mem_map(0x403c8000, 0xd000, 3)
            if codec:
                # Warm boot with USB still running and inherited cache/MPU bits.
                self.set32(CCM + 0x80, 3)
                self.set32(USB + 0x140, 1)
                self.set32(0xe000ed14, 1 << 16)
                self.set32(0xe000ed94, 1)
            self.set32(GPIO3 + 8, 0 if codec else 1 << 5)
            self.set32(SAI + 0x40, 4 << 16)  # TX FIFO prefilled
            self.set32(PLL + 0x10, 1 << 31)
            self.set32(PLL + 0x30, 0x80002000 if spi_ready else 0)
            self.set32(PLL + 0x70, 1 << 31)
            if reconnect:
                # PLL bypassed at entry, VBUS present. Include half a ms per
                # poll to catch loss of fractional DWT cycles across rollover.
                self.set32(PLL + 0x10, (1 << 31) | (1 << 16) | 2)
                self.set32(PLL + 0x1c0, 8)
            if usb:
                self.set32(USB + 0x124, 8)  # DCCPARAMS.DEN
                self.set32(USB + 0x184, 1 << 9)  # PORTSC1 high speed
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.dma_control, begin=DMA+0x1a, end=DMA+0x1f)
            for kind in (uc.UC_HOOK_MEM_READ, uc.UC_HOOK_MEM_WRITE):
                cpu.hook_add(kind, self.dma_error, begin=DMA+0x2c, end=DMA+0x2c)
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.clean_line, begin=0xe000ef68, end=0xe000ef68)
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.lcd_request, begin=SPI+0x1c, end=SPI+0x1c)
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.enable_fpu, begin=0xe000ed88, end=0xe000ed88)
            # USBCMD.RST self-clears. DCCPARAMS.DEN = 0 requests the early return.
            cpu.hook_add(uc.UC_HOOK_MEM_READ, self.usb_reset, begin=USB + 0x140, end=USB + 0x140)
            # The virtual clock advances by one period per main loop.
            # Start near rollover to exercise wrapping_sub on the first pair.
            delay, = (addr for name, addr in self.sym.items() if name.endswith("::gp180_board::delay_us"))
            cpu.hook_add(uc.UC_HOOK_CODE, self.skip_delay, begin=delay, end=delay)
            for name, addr in self.sym.items():
                if "::sai_codec::delay_cycles" in name:
                    cpu.hook_add(uc.UC_HOOK_CODE, self.skip_delay, begin=addr, end=addr)
            cpu.hook_add(uc.UC_HOOK_MEM_READ, self.tick, begin=CYCLES, end=CYCLES)
            cpu.hook_add(uc.UC_HOOK_MEM_READ, self.read_input, begin=GPIO1, end=GPIO2 + 0xfff)
            cpu.hook_add(uc.UC_HOOK_MEM_READ, self.read_spi, begin=SPI + 0x14, end=SPI + 0x14)
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.output, begin=GPIO1, end=GPIO2 + 0xfff)
            cpu.hook_add(uc.UC_HOOK_MEM_WRITE, self.write_spi, begin=SPI + 0x60, end=SPI + 0x64)
        cpu.hook_add(uc.UC_HOOK_MEM_INVALID, self.invalid_memory)
        try:
            while True:
                limit = 500_000_000
                cpu.emu_start(pc, 0xffffffff, count=limit if core == M7 else 5000)
                if not self.inject:
                    break
                self.inject = False
                pc = cpu.reg_read(arm.UC_ARM_REG_LR)
                if usb:
                    self.enumerate_usb()
                else:
                    self.audio()
        except uc.UcError as error:
            at = cpu.reg_read(arm.UC_ARM_REG_PC)
            lr, sp = cpu.reg_read(arm.UC_ARM_REG_LR), cpu.reg_read(arm.UC_ARM_REG_SP)
            fault = getattr(self, "fault", "")
            raise RuntimeError(f"ARM fault pc={at:#x}, lr={lr:#x}, sp={sp:#x}, loop={self.loops} {fault}") from error
        assert cpu.reg_read(arm.UC_ARM_REG_PRIMASK) == int(core != M7)
        assert self.get(0xe000ed08) == 0
        assert self.get(0xe000e010) == 0
        if core == M7:
            assert self.get(0xe000ed14) & (3 << 16) == (3 << 16) and self.get(0xe000ed94) == 5
            # The untouched low end detects collisions in these traces. It
            # does not bound stack depth under arbitrary IRQ preemption.
            base = self.sym["__ebss"]
            stack = cpu.mem_read(base, sp-base)
            untouched = len(stack) - len(stack.lstrip(b"\xa5"))
            assert untouched >= 512, f"stack/DTCM collision risk: {untouched} untouched bytes"
            print(f"DTCM untouched stack prefix {untouched}/{len(stack)} bytes")
        if core == M7:
            self.check()
        else:
            assert self.get(self.sym["C1_STATUS"]) == 0xa5a5a5a5
            print("PASS unsupported core stops before board access")

    def dma_error(self, cpu, access, addr, size, value, data):
        if access == uc.UC_MEM_WRITE:
            self.dma_errors &= ~value  # write one to clear
        else:
            self.set32(addr, self.dma_errors)

    def dma_control(self, cpu, access, addr, size, value, data):
        # SERQ/CERQ and CDNE are byte-wide command registers.
        if size != 1 or value not in (7, 0x40):
            return
        if addr in (DMA+0x1a, DMA+0x1b):
            erq = self.get(DMA+12)
            mask = 1 << 7 if value == 7 else 0xffffffff
            self.set32(DMA+12, erq | mask if addr == DMA+0x1b else erq & ~mask)
        if addr == DMA+0x1c:
            self.set32(LCD_TCD+28, self.get(LCD_TCD+28) & ~0x80)

    def clean_line(self, cpu, access, addr, size, value, data):
        if 0x80400000 <= value < 0x82000000:
            self.lcd_clean.add(value & ~31)

    def lcd_request(self, cpu, access, addr, size, value, data):
        if not value:
            return
        assert value == 1 and size == 4 and self.get(DMA+12) & 128
        assert self.get(DMAMUX + 7*4) == 0x80000050
        src, step, attr, n, last, dst, inc, count, dlast, csr, total = struct.unpack(
            "<IhHIiIhHiHH", cpu.mem_read(LCD_TCD, 32))
        assert (step, attr, n, dst, inc, dlast, csr) == (2, 0x101, 2, SPI+0x64, 0, 0, 8)
        assert 0 < count == total <= 25600 and count == self.lcd.left, (count, self.lcd.left)
        assert src % 32 == 0 and 0x80400000 <= src < src + 2*count <= self.sym["__eext"]
        # Verify the DMA staging buffer has been cleaned before the request.
        assert all(line in self.lcd_clean for line in range(src, src + 2*count, 32))
        self.lcd_clean.clear()
        assert self.pins & RESET and self.pins & DC and self.lcd.tcr == 0x8000f
        self.lcd_dma.append((self.loops, self.lcd.origin[0x2a], self.lcd.origin[0x2b], count))
        for (pixel,) in struct.iter_unpack("<H", cpu.mem_read(src, count*2)):
            self.lcd.send(True, pixel)
        self.set32(LCD_TCD, src + count*2 + last)
        self.lcd_complete()

    def lcd_complete(self):
        # eDMA completes one major loop, reloads CITER, sets DONE, clears ERQ7.
        self.set32(LCD_TCD+28, self.get(LCD_TCD+28) | 0x80)
        self.set32(DMA+12, self.get(DMA+12) & ~128)

    def invalid_memory(self, cpu, access, addr, size, value, data):
        self.fault = f"invalid memory access={access}, addr={addr:#x}, size={size}"
        return False

    def button(self, index):
        return 0

    def set32(self, addr, value):
        self.cpu.mem_write(addr, struct.pack("<I", value))

    def get(self, addr, size=4):
        return int.from_bytes(self.cpu.mem_read(addr, size), "little")

    def skip_delay(self, cpu, addr, size, data):
        # Pause thread mode for a burst of synthetic half-buffer IRQs, then
        # stop servicing DMA. The firmware must detect the stall and mute.
        pause = (self.codec and self.loops < 3) or (self.usb and self.loops == 0)
        pause |= self.sustained and self.codec and self.get(self.sym["C1_STATUS"]+4) == self.loops+1
        pause |= self.reconnect and self.loops == 8
        if (pause and self.get(self.sym["C1_STATUS"]) == MAGIC
                and self.get(self.sym["C1_STATUS"]+4) == self.loops+1):
            self.inject = True
            cpu.emu_stop()
        else:
            cpu.reg_write(arm.UC_ARM_REG_PC, cpu.reg_read(arm.UC_ARM_REG_LR))

    def endpoint(self, slot):
        qh = self.get(USB + 0x158)
        assert 0x20200000 <= qh <= 0x20203800 and qh % 2048 == 0
        dtd = self.get(qh + 64 * slot + 8)
        assert 0x20200000 <= dtd <= 0x20203fe0 and dtd % 32 == 0
        token, buf = struct.unpack("<2I", self.cpu.mem_read(dtd + 4, 8))
        length = token >> 16
        assert token & 0x8080 == 0x8080
        assert length == 0 or 0x20200000 <= buf < buf + length <= 0x20204000
        return dtd, buf, length

    def enumerate_usb(self):
        """Feed SETUP packets through the queue heads installed by the ELF."""
        cpu = self.cpu
        irq = self.get(129 * 4)
        assert irq & 1 and irq != self.get(2 * 4)
        assert self.get(0xe000e10c) & (1 << 17) and self.get(USB + 0x1a8) & 3 == 2
        qh = self.get(USB + 0x158)
        assert self.get(qh) == 0x408000 and self.get(qh + 64) == 0x400000
        saved = cpu.context_save()

        def interrupt(status=1, setup=0, complete=0):
            self.set32(USB + 0x144, status)
            self.set32(USB + 0x1ac, setup)
            self.set32(USB + 0x1bc, complete)
            cpu.reg_write(arm.UC_ARM_REG_LR, 0x37ffd)
            cpu.emu_start(irq, 0x37ffc, count=100_000)
            assert cpu.reg_read(arm.UC_ARM_REG_PC) == 0x37ffc
            cpu.context_restore(saved)
            for off in (0x144, 0x1ac, 0x1bc, 0x1b0, 0x1b4):
                self.set32(USB + off, 0)

        def control(kind, request, value, count=0, index=0):
            cpu.mem_write(qh + 40, struct.pack("<BBHHH", kind, request, value, index, count))
            interrupt(setup=1)
            dtd, buf, length = self.endpoint(1)
            assert length <= count and self.get(USB + 0x1c0) & 0x10001 == 0
            self.set32(dtd + 4, 0)
            if count:
                out, _, n = self.endpoint(0)
                assert n == 0
                self.set32(out + 4, 0)
            return bytes(cpu.mem_read(buf, length)) if length else b""

        interrupt(status=1 << 6)
        device = control(0x80, 6, 0x100, 18)
        assert len(device) == 18 and device[8:12] == bytes.fromhex("ef 84 88 01")
        assert device[12:14] == (b"\x07\x04")
        control(0, 5, 5)
        assert self.get(USB + 0x154) == 11 << 24
        product = control(0x80, 6, 0x302, 255, 0x409)
        assert product[:2] == bytes([len(product), 3])
        assert product[2:].decode("utf-16le") == "OpenGP180 E1"
        config = control(0x80, 6, 0x200, 512)
        assert config[:2] == b"\x09\x02" and len(config) == int.from_bytes(config[2:4], "little")
        control(0, 9, 1)
        assert control(0x80, 8, 0, 1) == b"\x01"
        # Hand an entire private status query to EP3 OUT, then resume the main loop.
        dtd, buf, length = self.endpoint(6)
        assert length == 512
        cpu.mem_write(buf, bytes.fromhex("04 f0 7d 47 07 50 01 f7"))
        self.set32(dtd + 4, (length - 8) << 16)
        interrupt(complete=1 << 3)
        assert self.endpoint(6)[2] == length

    def midi_reply(self, status):
        _, buf, length = self.endpoint(7)
        data = self.cpu.mem_read(buf, length)
        assert length == 88 and data[::4] == bytes([4] * 21 + [7])
        sysex = bytes(b for i, b in enumerate(data) if i % 4)
        assert sysex[:5] == bytes.fromhex("f0 7d 47 50 02") and sysex[-1] == 0xf7
        words = tuple(sum(sysex[i + j] << (7 * j) for j in range(5)) for i in range(5, 65, 5))
        assert words[:8] == status and words[8:] == (0, 0, 0, 0), words
        print("PASS IRQ113 USB enumeration, OpenGP180, EP3 MIDI status request and reply")

    def audio(self):
        """Call the IRQ10 vector with DMA halves as programmed by the ELF."""
        cpu = self.cpu
        irq = self.get(26 * 4)
        assert irq & 1 and irq != self.get(2 * 4) and self.get(0xe000e100) & (1 << 10)
        assert cpu.reg_read(arm.UC_ARM_REG_PRIMASK) == 0
        assert self.get(DMAMUX + 10 * 4) == 0x80000013
        assert self.get(DMAMUX + 26 * 4) == 0x80000014
        assert self.get(RX) == SAI + 0xa0 and self.get(TX + 16) == SAI + 0x20
        assert self.get(RX + 30, 2) == 768 and self.get(TX + 30, 2) == 256
        rx, tx = self.get(RX + 16), self.get(TX)
        lo, hi = (0x20200000, 0x20204000)
        assert lo <= rx <= hi - 3072 and lo <= tx <= hi - 1024
        assert rx + 3072 <= tx or tx + 1024 <= rx
        if self.loops == 0:
            assert not any(cpu.mem_read(tx, 1024)), "stale samples before first IRQ"
        # Simulate write-one-to-clear status bits for normal operation.
        self.set32(DMA + 0x2c, 0)
        for addr in (SAI + 8, SAI + 0x88):
            assert self.get(addr) & 0x80000001 == 0x80000001
            self.set32(addr, self.get(addr) & ~0x1c0000)
        samples = bytearray()
        for i in range(64):
            x = int(60_000_000 * math.sin(2 * math.pi * i / 64))
            samples.extend(struct.pack("<6i", x, 0, 0, x * 10, 0, 0))
        # 48 x 64 frames at 48 kHz correspond to one virtual 64 ms interval.
        saved = cpu.context_save()
        blocks = 3 if self.sustained and self.loops >= 4 else 48
        for block in range(blocks):
            half = (self.loops * blocks + block) % 2
            other = tx + (1 - half) * 512
            preserved = cpu.mem_read(other, 512)
            cpu.mem_write(rx + half * 1536, bytes(samples))
            cpu.mem_write(RX + 22, struct.pack("<H", 384 * (1 + half)))
            cpu.mem_write(TX + 22, struct.pack("<H", 128 * (1 + half)))
            cpu.reg_write(arm.UC_ARM_REG_LR, 0x37ffd)
            self.in_audio = True
            cpu.emu_start(irq, 0x37ffc, count=5_000_000)
            self.in_audio = False
            assert cpu.reg_read(arm.UC_ARM_REG_PC) == 0x37ffc
            cpu.context_restore(saved)
            assert cpu.mem_read(other, 512) == preserved, "modified live TX half"
            out = struct.unpack("<128i", cpu.mem_read(tx + half * 512, 512))
            if self.loops < 2:
                assert not any(out), "premature audio"
            elif block > 4 or blocks == 3:
                for channel in (out[::2], out[1::2]):
                    assert 1000 < max(map(abs, channel)) < (1 << 30)
        if self.loops == 2:
            print("PASS IRQ10 via SAI1 DMA, 96 muted blocks then 48 stereo output blocks")

    def yield_hint(self, cpu, data):
        # Unicorn 2.1.4 reports a Thumb YIELD at the following PC.
        return self.get(cpu.reg_read(arm.UC_ARM_REG_PC) - 2, 2) == 0xbf10

    def usb_reset(self, cpu, access, addr, size, value, data):
        self.set32(addr, self.get(addr) & ~2)

    @staticmethod
    def enable_fpu(cpu, access, addr, size, value, data):
        # Mirror the emulated SCB CPACR into Unicorn's coprocessor state.
        cpu.reg_write(arm.UC_ARM_REG_C1_C0_2, value)
        cpu.reg_write(arm.UC_ARM_REG_FPEXC, 1 << 30 if value & 0xf00000 == 0xf00000 else 0)

    def read_input(self, cpu, access, addr, size, value, data):
        if addr == GPIO2 + 8:
            assert self.bits == self.reads < 32 and self.pins & LOAD and not self.pins & CLK
            # Four serial bytes, MSB first. Include noise outside the button mask.
            serial = ~(self.raw | 0xfff00000)
            self.set32(addr, MISO if serial & (1 << (self.bits ^ 7)) else 0)
            self.reads += 1
        elif addr == GPIO1 + 0x18:
            # GPIO_ISR latches the selected TE edge independently of GPIO_IMR.
            self.te_polls += 1
            epoch = self.get(CYCLES) // self.te_period_cycles
            if self.te_source and epoch != self.te_epoch and 0x35 in self.lcd.params:
                edge = 3 if self.lcd.native else 2  # falling / rising
                assert self.get(GPIO1+0xc) >> 18 & 3 == edge and not self.get(GPIO1+0x14) & TE
                self.te_epoch = epoch
                self.te_pending = True
                self.te_edges += 1
            self.set32(addr, TE if self.te_pending else 0)
        elif addr == GPIO1 + 8:
            levels = ((~self.raw >> 24) & 1) << 24 | ((~self.raw >> 25) & 1) << 26
            self.set32(addr, levels | (1 << 11))
        else:
            assert addr in (GPIO1, GPIO1+4, GPIO1+0xc, GPIO1+0x14, GPIO1+0x1c, GPIO2, GPIO2+4), hex(addr)

    def output(self, cpu, access, addr, size, value, data):
        assert size == 4
        if addr == GPIO1 + 4:
            assert not value & ~((1 << 28) | (1 << 27))
        elif addr in (GPIO1 + 0x84, GPIO1 + 0x88) and value == 1 << 27:
            pass
        elif addr == GPIO1 + 0x14:
            assert value == 0
        elif addr == GPIO1 + 0xc:
            assert value & ~(3 << 18) == 0
        elif addr == GPIO1 + 0x1c:
            assert value & TE == 0
        elif addr == GPIO1 + 0x18 and value == TE:
            self.te_pending = False
            self.te_clears += 1
        elif addr == GPIO1:
            assert value == 0
        elif addr in (GPIO1 + 0x88, GPIO1 + 0x18):
            assert value == 1 << 28
        elif addr == GPIO2 + 4:
            assert value & ~OUTPUTS == 0
        else:
            assert addr in (GPIO2 + 0x84, GPIO2 + 0x88) and value & ~OUTPUTS == 0, hex(addr)
            old = self.pins
            self.pins = old | value if addr == GPIO2 + 0x84 else old & ~value
            assert not self.pins & BOOST, "GP-180 attempted to source VBUS"
            if self.pins & MUTES:
                assert self.codec and (self.loops in (2, 3, 4) or self.sustained and self.loops >= 2)
                assert self.pins & MUTES == 1 << 13
            rise = self.pins & ~old
            if old & LOAD and not self.pins & LOAD:
                assert self.pins & DIGITAL_ROUTE, "unexpected GP-180 analog bypass"
                assert not self.loading
                if not self.scans:
                    assert self.get(USB + 0x140) & 1 == 0, "old USB queues still live"
                    for region in ("dma", "ram"):
                        base, end = self.sym["__s_" + region], self.sym["__e_" + region]
                        assert not any(cpu.mem_read(base, end - base)), "stale OCRAM"
                self.loading = True
                self.raw = self.button(len(self.scans))
                self.bits = self.reads = self.tx = 0
            if rise & CLK:
                assert self.loading and self.bits + 1 == self.reads
                self.tx |= bool(self.pins & MOSI) << (self.bits ^ 7)
                self.bits += 1
            if rise & LATCH:
                assert self.loading and self.bits == self.reads == 32
                self.scans.append((self.tx, bool(self.pins & DIRECT)))
                self.loading = False

    def read_spi(self, cpu, access, addr, size, value, data):
        self.set32(addr, 0x401 if self.spi_ready else 0x800)  # TDF/TCF or TEF

    def write_spi(self, cpu, access, addr, size, value, data):
        assert size == 4
        if addr == SPI + 0x60:
            self.lcd.tcr = value
        else:
            assert self.pins & RESET
            self.lcd.send(self.pins & DC, value)
