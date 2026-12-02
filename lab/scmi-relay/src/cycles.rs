//! This core's SysTick as a free-running 24-bit cycle counter (clk_sys, 200 MHz). Each core has
//! its own; the fixture owns both. The image declares no `systick`, so no product code owns them,
//! and the counter runs without its exception (TICKINT stays 0, as rp1-rt's startup leaves it).
pub const MASK: u32 = 0xff_ffff;
const CSR: *mut u32 = 0xe000_e010 as *mut u32;
const RVR: *mut u32 = 0xe000_e014 as *mut u32;
const CVR: *mut u32 = 0xe000_e018 as *mut u32;
/// Enable on clk_sys without the exception.
const FREE_RUN: u32 = 0b101;

pub fn init() {
    unsafe {
        RVR.write_volatile(MASK);
        CVR.write_volatile(0);
        CSR.write_volatile(FREE_RUN);
    }
}

#[inline(always)]
pub fn cycle() -> u32 {
    MASK - unsafe { CVR.read_volatile() }
}
