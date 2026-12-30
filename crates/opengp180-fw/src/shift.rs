// SPDX-License-Identifier: GPL-3.0-only
//! The physical GP-150 bus and the GP-180 RAM fixture use identical clocking.
//! Fixed TX/RX width prevents accidentally omitting the fourth GP-180 byte.
use opengp150_core::device::io::SR_GPIO2;

#[inline(always)]
pub fn exchange<const N: usize>(
    tx: [u8; N],
    mut write: impl FnMut(u8, bool),
    mut read: impl FnMut(u8) -> bool,
) -> [u8; N] {
    let [clock, latch, load, miso, mosi] = SR_GPIO2;
    let mut rx = [0u8; N];
    write(load, false);
    write(load, false);
    write(load, true);
    for (out, input) in tx.into_iter().zip(rx.iter_mut()) {
        for bit in (0..8).rev() {
            write(mosi, out & (1 << bit) != 0);
            *input |= (read(miso) as u8) << bit;
            write(clock, true);
            write(clock, true);
            write(clock, false);
        }
    }
    write(latch, true);
    write(latch, true);
    write(latch, false);
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_every_bit_msb_first_then_latches() {
        fn trace<const N: usize>(tx: [u8; N]) {
            let mut bits = Vec::new();
            let mut clock = false;
            let mut data = false;
            let mut reads = 0;
            let mut latched = false;
            let rx = exchange(
                tx,
                |pin, high| match pin {
                    25 => data = high,
                    11 => {
                        if high && !clock {
                            assert!(!latched);
                            bits.push(data);
                        }
                        clock = high;
                    }
                    14 if high => latched = true,
                    14 | 21 => (),
                    _ => panic!("unexpected pin"),
                },
                |pin| {
                    assert_eq!(pin, 24);
                    reads += 1;
                    reads % 8 == 1
                },
            );
            assert!(latched);
            assert_eq!(rx, [0x80; N]);
            assert_eq!(bits.len(), 8 * N);
            for (i, bit) in bits.iter().enumerate() {
                assert_eq!(*bit, tx[i / 8] & (0x80 >> (i % 8)) != 0);
            }
        }
        trace([0x61]);
        trace([0x01, 0x23, 0x45, 0xed]);
    }
}
