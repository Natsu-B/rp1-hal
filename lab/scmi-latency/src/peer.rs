//! What proc1 does during a batch.
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Release},
};

pub const WFE: u32 = 0;
pub const SRAM: u32 = 1;
pub const ISRAM: u32 = 2;
pub const REPORT: u32 = 3;

#[unsafe(link_section = ".shared")]
static WANTED: AtomicU32 = AtomicU32::new(WFE);
#[unsafe(link_section = ".shared")]
static SELECTED: AtomicU32 = AtomicU32::new(u32::MAX);

/// Proc0: returns once proc1 is in `condition`.
pub fn select(condition: u32) {
    WANTED.store(condition, Release);
    rp1_rt::send_event();
    while SELECTED.load(Acquire) != condition {
        core::hint::spin_loop();
    }
}

/// 32-bit instructions in a row, so the core fetches a word per cycle.
macro_rules! fetch {
    () => {
        for _ in 0..64 {
            unsafe {
                core::arch::asm!(
                    ".rept 256",
                    "nop.w",
                    ".endr",
                    options(nomem, nostack, preserves_flags)
                )
            };
        }
    };
}

/// `cold` keeps it in shared SRAM although its caller is in ISRAM.
#[rp1_rt::cold]
fn busy_sram() {
    fetch!();
}

#[rp1_rt::isram]
fn busy_isram() {
    fetch!();
}

#[rp1_rt::isram]
pub fn run(report: fn()) -> ! {
    loop {
        let wanted = WANTED.load(Acquire);
        if SELECTED.load(Acquire) != wanted {
            if wanted == REPORT {
                report();
            }
            SELECTED.store(wanted, Release);
        }
        match wanted {
            SRAM => busy_sram(),
            ISRAM => busy_isram(),
            _ => rp1_rt::wait_for_event(),
        }
    }
}
