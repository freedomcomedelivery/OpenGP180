// SPDX-License-Identifier: GPL-3.0-only
//! TX-only LPSPI LCD bursts. Stock GP-180 v1.1.1 routes source 0x50
//! to eDMA7 at 0x301b8/0x22590. SAI (10/26) and BT (8/24) stay live.
use crate::{
    edma::{self, Tcd},
    hal::{EDMA_BASE, SCB_DCCMVAC, dsb, mmio_read32, mmio_write32},
};

const TX: u8 = 7;
const SPI: usize = 0x403a_0000;
const DER: usize = SPI + 0x1c;
const ERR: usize = EDMA_BASE + 0x2c;
const CSR: usize = EDMA_BASE + 0x1000 + TX as usize * 32 + 0x1c;
const ACTIVE: u32 = 1 << 6;

/// # Safety
/// Foreground only, after SAI has initialized eDMA. Caller owns the 32-byte
/// aligned staging area in SDRAM, including padding of the final cache line.
/// Keep its wire-order RGB565 pixels immutable until done or abort. Configure
/// the LCD window, D/C, 16-bit TCR with RXMSK and TX watermark beforehand.
pub unsafe fn start(src: *const u16, pixels: usize) {
    let base = src as usize;
    unsafe {
        abort();
        if !(1..=25_600).contains(&pixels)
            || base & 31 != 0
            || base < 0x8040_0000
            || base > 0x8200_0000 - 2 * pixels
            || mmio_read32(CSR) & ACTIVE != 0
        {
            return;
        }
        // The framebuffer is WBWA. Clean only the separate TX staging
        // lines to PoC. Never invalidate code or live CPU data here.
        dsb();
        for addr in (base..base + 2 * pixels).step_by(32) {
            SCB_DCCMVAC.write(addr as u32);
        }
        dsb();
        edma::route_channel(TX, 0x50, false);
        edma::write_tcd(
            TX,
            &Tcd {
                saddr: base as u32,
                soff: 2,
                attr: Tcd::attr_sizes(1, 1),
                nbytes_mloffno: 2,
                slast: 0,
                daddr: (SPI + 0x64) as u32,
                doff: 0,
                citer_elinkno: pixels as u16,
                dlast_sga: 0,
                csr: Tcd::CSR_DREQ,
                biter_elinkno: pixels as u16,
            },
        );
        dsb();
        edma::enable_request(TX);
        mmio_write32(DER, 1);
        dsb();
    }
}

/// DMA completion means FIFO handoff. The caller still waits for the
/// last serial clock before changing D/C, window or frame width.
pub fn done() -> Result<bool, ()> {
    unsafe {
        if mmio_read32(DER) & 1 == 0
            || edma::err_mask() & (1 << TX) != 0
            || mmio_read32(SPI + 0x14) & 0x1800 != 0
        {
            abort();
            return Err(());
        }
        if !edma::channel_done(TX) {
            return Ok(false);
        }
        mmio_write32(DER, 0);
        dsb();
        Ok(true)
    }
}

/// Quiesce this single request without resetting the controller or
/// acknowledging errors belonging to any audio or Bluetooth channel.
pub fn abort() {
    unsafe {
        mmio_write32(DER, 0);
        edma::disable_request(TX);
        dsb();
        for _ in 0..4096 {
            if mmio_read32(CSR) & ACTIVE == 0 {
                edma::clear_done(TX);
                edma::clear_interrupt(TX);
                if edma::err_mask() & (1 << TX) != 0 {
                    mmio_write32(ERR, 1 << TX);
                }
                break;
            }
        }
        dsb();
    }
}
