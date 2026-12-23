//! Words between the two cores. Each has one writer.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_rt::shared;

#[path = "../words.rs"]
mod words;
pub use words::*;

/// The end reason of a core that Linux told to stop.
pub const STOP_CODE: u32 = 0x1ea5;

/// The last new words of `LEASE` proc1 saw, each `[before, after, word]`: it landed after the TIMER
/// µs `before` (the start of the last look that read another word) and not after `after`.
pub const LANDINGS: usize = 32;

/// One release of EN as proc1 saw it at the pads, TIMER µs. A `*_low`/`*_high` pair is the last
/// sample before the edge and the first after it.
pub struct Episode {
    /// Releases seen since the start.
    pub count: AtomicU32,
    pub arm: AtomicU32,
    pub rise: [AtomicU32; 2],
    pub fall: [AtomicU32; 2],
    /// PWM's rising edges while EN was high.
    pub edges: AtomicU32,
    /// Samples from W_ALLOW_US after EN's fall to the next release, and those with PWM high.
    pub after: AtomicU32,
    pub after_high: AtomicU32,
    /// The longest time between two samples since EN rose.
    pub gap: AtomicU32,
}

pub struct Shared {
    /// proc1, except `print`.
    pub landings: [[AtomicU32; 3]; LANDINGS],
    /// New words of `LEASE` since the start.
    pub landed: AtomicU32,
    pub episode: Episode,
    /// TIMER µs of the last set-point (control image).
    pub target_at: AtomicU32,
    /// EN's level at the last sample.
    pub enabled: AtomicU32,
    /// 1: proc0 shall stop. proc0 writes `stopped_at` just before it does.
    pub stop: AtomicU32,
    pub stopped_at: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Shared {}

#[shared]
pub static SHARED: Shared = Shared {
    landings: [const { [const { AtomicU32::new(0) }; 3] }; LANDINGS],
    landed: AtomicU32::new(0),
    episode: Episode {
        count: AtomicU32::new(0),
        arm: AtomicU32::new(0),
        rise: [const { AtomicU32::new(0) }; 2],
        fall: [const { AtomicU32::new(0) }; 2],
        edges: AtomicU32::new(0),
        after: AtomicU32::new(0),
        after_high: AtomicU32::new(0),
        gap: AtomicU32::new(0),
    },
    target_at: AtomicU32::new(0),
    enabled: AtomicU32::new(0),
    stop: AtomicU32::new(0),
    stopped_at: AtomicU32::new(0),
};

/// Add 1 to a word this core alone writes.
#[inline(always)]
pub fn count(word: &AtomicU32) {
    word.store(word.load(Relaxed).wrapping_add(1), Relaxed);
}

/// TIMER µs (low word).
pub fn now() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

#[inline(always)]
pub fn link_read(offset: usize) -> u32 {
    unsafe { ((rp1_proto::LINK_START as usize + offset) as *const u32).read_volatile() }
}

/// A lab word of the link page.
pub fn link_write(offset: usize, value: u32) {
    unsafe { ((rp1_proto::LINK_START as usize + offset) as *mut u32).write_volatile(value) }
}
