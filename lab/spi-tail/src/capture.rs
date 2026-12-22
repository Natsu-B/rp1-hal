//! Proc0-only log in undeclared link-page space above the SCMI mailbox.
use core::fmt::{self, Write};

const CAPACITY: usize = rp1_proto::lab::START - 0x1908;
const HEAD: *mut u32 = (rp1_proto::LINK_START + 0x1900) as *mut u32;
const LOST: *mut u32 = HEAD.wrapping_add(1);
const DATA: *mut u8 = HEAD.wrapping_add(2).cast();

pub(super) fn init() {
    // The image has no declared shared regions; SCMI ends at offset 0x18c0.
    unsafe {
        LOST.write_volatile(0);
        HEAD.write_volatile(0);
    }
}

pub(super) fn write(args: fmt::Arguments<'_>) -> fmt::Result {
    Sink.write_fmt(args)
}

struct Sink;

impl Write for Sink {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Proc0 thread is the sole writer. Publish only after the text is visible.
        unsafe {
            let start = HEAD.read_volatile() as usize;
            if start + s.len() > CAPACITY {
                LOST.write_volatile(LOST.read_volatile() + 1);
                return Ok(());
            }
            for (i, byte) in s.bytes().enumerate() {
                DATA.add(start + i).write_volatile(byte);
            }
            rp1_proto::barrier();
            HEAD.write_volatile((start + s.len()) as u32);
        }
        Ok(())
    }
}
