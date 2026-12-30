/* SPDX-License-Identifier: GPL-3.0-only */
/* E1. The GP-180 loader installs S1 at zero. Check S2 at the stock SDRAM
   address before executing there. Both segments precede the E1 journal. */
MEMORY {
 ITCM (rx) : ORIGIN = 0, LENGTH = 224K
 DTCM (rw) : ORIGIN = 0x20000000, LENGTH = 32K
 DMA (rw) : ORIGIN = 0x20200000, LENGTH = 16K
 RAM (rw) : ORIGIN = 0x20204000, LENGTH = 496K
 XIP (rx) : ORIGIN = 0x80000000, LENGTH = 3M
 EXT (rw) : ORIGIN = 0x80400000, LENGTH = 28M
}
ENTRY(Reset_Handler);
_stack_start = ORIGIN(DTCM) + LENGTH(DTCM);
SECTIONS {
 .vector_table 0 : { KEEP(*(.vector_table)); } > ITCM
 .itcm : {
   KEEP(*(.text.Reset_Handler));
   . = ALIGN(4);
   KEEP(*(.rodata.itcm.device));
   KEEP(*(.rodata.itcm.stage));
   KEEP(*(.rodata.itcm.identity));
   *(.text.itcm_boot .text.itcm_boot.*);
   *(.text.itcm_init .text.itcm_irq);
   *(.text.*gp180_store* .rodata.*gp180_store*);
   *(.text.__aeabi_mem* .text.*compiler_builtins*mem*);
   *(.rodata.itcm .rodata.itcm.*);
   *(.text.itcm*);
   . = ALIGN(4);
   __end_itcm = .;
 } > ITCM
 .text ORIGIN(XIP) : {
   *(.text .text.* .rodata .rodata.*);
   . = ALIGN(4);
 } > XIP
 .data : {
   __sdata = .; *(.data .data.*); . = ALIGN(4); __edata = .;
 } > DTCM AT > XIP
 __sidata = LOADADDR(.data);
 __eimage = LOADADDR(.data) + SIZEOF(.data);
 .bss (NOLOAD) : {
   __sbss = .; *(.bss .bss.*); *(COMMON); . = ALIGN(8); __ebss = .;
 } > DTCM
 .ocram_dma (NOLOAD) : {
   __s_dma = .; *(.ocram_dma .ocram_dma.*); . = ALIGN(32); __e_dma = .;
 } > DMA
 .ocram_bss (NOLOAD) : {
   __s_ram = .; *(.ocram_bss .ocram_bss.*); . = ALIGN(32); __e_ram = .;
 } > RAM
 .sdram_bss (NOLOAD) : {
   __sext = .; *(.sdram_bss .sdram_bss.*); . = ALIGN(32); __eext = .;
 } > EXT
 /DISCARD/ : { *(.ARM.exidx* .ARM.extab*); }
}
ASSERT(SIZEOF(.vector_table) == 704, "vector count");
ASSERT(ADDR(.itcm) == 704 && Reset_Handler < 224K, "missing ITCM reset");
ASSERT(__end_itcm + 12 <= 224K, "no room for S2 integrity record");
ASSERT(__ebss <= ORIGIN(DTCM)+8K, "stack headroom");
ASSERT((ADDR(.ocram_dma) & 2047) == 0, "USB descriptor alignment");
