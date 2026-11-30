//! Proc0's SysTick as a free-running 24-bit cycle counter, and its relation to the 1 MHz timer.
use super::now;

pub const MASK: u32 = 0xff_ffff;
const CSR: *mut u32 = 0xe000_e010 as *mut u32;
const RVR: *mut u32 = 0xe000_e014 as *mut u32;
const CVR: *mut u32 = 0xe000_e018 as *mut u32;
/// Enable on clk_sys without the exception.
const FREE_RUN: u32 = 0b101;
const EDGE_TRIES: usize = 8;

/// The fixture owns proc0's SysTick.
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

/// The timer read `tick` for the first time between cycles `lo` and `hi`.
#[derive(Clone, Copy)]
pub struct Edge {
    pub tick: u32,
    pub lo: u32,
    pub hi: u32,
}

impl Edge {
    fn width(&self) -> u32 {
        self.hi.wrapping_sub(self.lo) & MASK
    }
}

#[inline(always)]
fn stamp() -> (u32, u32, u32) {
    (cycle(), now(), cycle())
}

/// The narrowest of several timer edges. An interrupt only widens an attempt.
#[rp1_rt::isram]
pub fn edge() -> Edge {
    let mut best = one_edge();
    for _ in 1..EDGE_TRIES {
        let next = one_edge();
        if next.width() < best.width() {
            best = next;
        }
    }
    best
}

#[inline(always)]
fn one_edge() -> Edge {
    let mut previous = stamp();
    loop {
        let next = stamp();
        if next.1 == previous.1.wrapping_add(1) {
            return Edge {
                tick: next.1,
                lo: previous.0,
                hi: next.2,
            };
        }
        previous = next;
    }
}
