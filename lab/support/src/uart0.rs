//! A UART0 writer that needs no driver: the platform init configured UART0, and the image
//! makes one core its sole writer at a time.
use crate::{read, until, write};

pub const DATA: usize = 0x4003_0000;
pub const FLAGS: usize = DATA + 0x18;
pub const TX_FULL: u32 = 1 << 5;
pub const BUSY: u32 = 1 << 3;

/// With `Some(sum)`, folds every byte written into the FNV-1a style `sum`.
pub struct Uart(pub Option<u32>);

impl core::fmt::Write for Uart {
    #[inline(never)]
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            // SAFETY: FLAGS and DATA are UART0's mapped registers. The platform init configured
            // UART0, and the image makes this core its sole writer while it logs.
            until(|| unsafe { read(FLAGS) } & TX_FULL == 0, 10_000)
                .map_err(|_| core::fmt::Error)?;
            unsafe { write(DATA, u32::from(byte)) };
            if let Some(sum) = &mut self.0 {
                *sum = (*sum ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            }
        }
        Ok(())
    }
}

pub fn write_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    core::fmt::write(&mut Uart(None), args)
}
