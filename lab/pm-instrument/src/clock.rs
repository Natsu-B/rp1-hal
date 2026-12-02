//! Per-core cycle stamps. The 1 MHz timer is the independent wrap and rate check.

use crate::rp1;
use rp1_hal::{log, timer::Timer};

pub const CSR: usize = 0xe000_e010;
pub const RVR: usize = 0xe000_e014;
pub const CVR: usize = 0xe000_e018;
pub const ICSR: usize = 0xe000_ed04;
pub const PENDSTSET: u32 = 1 << 26;
pub const PENDSTCLR: u32 = 1 << 25;
pub const MASK: u32 = 0xff_ffff;
pub const FREE_RUN: u32 = 0b101;

#[inline(always)]
pub fn read(addr: usize) -> u32 {
    unsafe { (addr as *const u32).read_volatile() }
}

#[inline(always)]
pub fn write(addr: usize, value: u32) {
    unsafe { (addr as *mut u32).write_volatile(value) }
}

#[inline(always)]
pub fn now() -> u32 {
    Timer::new().now_32().ticks()
}

#[inline(always)]
pub fn stamp() -> u32 {
    MASK - read(CVR)
}

#[inline(always)]
pub fn elapsed(from: u32, to: u32) -> u32 {
    to.wrapping_sub(from) & MASK
}

#[inline(always)]
pub fn wait_us(us: u32) {
    let start = now();
    while now().wrapping_sub(start) < us {
        core::hint::spin_loop();
    }
}

pub fn stop() {
    write(CSR, 0);
    write(ICSR, PENDSTCLR);
}

pub fn free_run() {
    stop();
    write(RVR, MASK);
    write(CVR, 0);
    write(CSR, FREE_RUN);
}

#[derive(Clone, Copy)]
pub struct Edge {
    pub us: u32,
    pub lo: u32,
    pub hi: u32,
}

#[rp1_rt::isram]
pub fn edge() -> Option<Edge> {
    let start = now();
    let mut lo = stamp();
    let mut us = now();
    loop {
        let next_lo = stamp();
        let next_us = now();
        let hi = stamp();
        if next_us == us.wrapping_add(1) {
            return Some(Edge {
                us: next_us,
                lo,
                hi,
            });
        }
        if next_us.wrapping_sub(start) > 50 {
            return None;
        }
        lo = next_lo;
        us = next_us;
    }
}

pub fn check(core: u8, hz: u32) {
    free_run();
    let begin = edge().unwrap();
    while now().wrapping_sub(begin.us) < 999 {
        core::hint::spin_loop();
    }
    let end = edge().unwrap();
    let delta = end.us.wrapping_sub(begin.us);
    // An interrupt before acquiring the second edge can shift it. Express the measured
    // rate as a conservative interval for 1,000 TIMER ticks.
    let lo = u64::from(elapsed(begin.hi, end.lo)) * 1000 / u64::from(delta);
    let hi = (u64::from(elapsed(begin.lo, end.hi)) * 1000).div_ceil(u64::from(delta));
    let mut stamp_min = u32::MAX;
    let mut stamp_max = 0;
    for _ in 0..256 {
        let first = stamp();
        let cost = elapsed(first, stamp());
        stamp_min = stamp_min.min(cost);
        stamp_max = stamp_max.max(cost);
    }
    log!(
        "PM_COUNTER core={core} hz={hz} syst_calib={:#x} dwt_ctrl={:#x} ticks={delta} lo={lo} hi={hi} edge0={} edge1={} stamps=256 stamp_min={stamp_min} stamp_max={stamp_max}\n",
        read(0xe000_e01c),
        read(0xe000_1000),
        elapsed(begin.lo, begin.hi),
        elapsed(end.lo, end.hi),
    )
    .unwrap();
}

/// TIMER_RAW timestamps bound the observation; the short signed cycle span can cross wrap.
pub fn signed_elapsed(from: u32, to: u32) -> i32 {
    let cycles = elapsed(from, to);
    ((cycles << 8) as i32) >> 8
}
