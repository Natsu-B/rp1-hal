//! Lab instrumentation of the safety outputs (`test-hooks`; products never enable it).
//!
//! Times are SysTick cycles of the core that measures (clk_sys); the counter is the monitor's or
//! the backstop's own SysTick, so a window spans at most one reload.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const SYST_RVR: usize = 0xe000_e014;
const SYST_CVR: usize = 0xe000_e018;

/// What the lab image reads. One writer per word: the monitor core except `stop_after`,
/// `stall_us` (the lab's thread, before the stimulus).
pub struct Stats {
    /// Ticks of the monitor (index 0) and the backstop (1).
    pub ticks: [AtomicU32; 2],
    /// The largest delay from the SysTick reload to the tick's first read of the counter
    /// (M and M', with the handler's entry), cycles.
    pub entry_max: [AtomicU32; 2],
    /// Releases that started (m2) and the longest PRIMASK window of one (m2..m4, W_r), cycles.
    pub releases: AtomicU32,
    pub release_max: AtomicU32,
    /// Stimulus: stall the monitor core with PRIMASK set for `stall_us` right after access
    /// number `stop_after` of the next release (1 = the first access after setting PRIMASK).
    /// 0 = off; cleared when it fires.
    pub stop_after: AtomicU32,
    pub stall_us: AtomicU32,
    /// TIMER µs (low word) when the stall began and when it ended; `stopped_at` is the access.
    pub stall_began: AtomicU32,
    pub stall_ended: AtomicU32,
    pub stopped_at: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Stats {}

// The monitor's handler writes it: resident like the handler (C-1).
#[rp1_rt::resident(shared)]
pub static STATS: Stats = Stats {
    ticks: [const { AtomicU32::new(0) }; 2],
    entry_max: [const { AtomicU32::new(0) }; 2],
    releases: AtomicU32::new(0),
    release_max: AtomicU32::new(0),
    stop_after: AtomicU32::new(0),
    stall_us: AtomicU32::new(0),
    stall_began: AtomicU32::new(0),
    stall_ended: AtomicU32::new(0),
    stopped_at: AtomicU32::new(0),
};

/// Cycles from `earlier` to `later`, two reads of the down-counting SysTick within one reload.
#[inline(always)]
pub fn elapsed(earlier: u32, later: u32) -> u32 {
    let reload = crate::read(SYST_RVR) & 0x00ff_ffff;
    if earlier >= later {
        earlier - later
    } else {
        earlier + reload + 1 - later
    }
}
#[inline(always)]
pub fn stamp() -> u32 {
    crate::read(SYST_CVR)
}

/// At a tick's entry: `which` 0 = monitor, 1 = backstop.
#[inline(always)]
pub(super) fn on_tick(which: usize) {
    let since_reload = (crate::read(SYST_RVR) & 0x00ff_ffff) - stamp();
    STATS.ticks[which].store(STATS.ticks[which].load(Relaxed).wrapping_add(1), Relaxed);
    if since_reload > STATS.entry_max[which].load(Relaxed) {
        STATS.entry_max[which].store(since_reload, Relaxed);
    }
}

/// The monitor's PRIMASK window of a release, counted in accesses.
pub(super) struct Release {
    began: Option<u32>,
    accesses: u32,
}
impl Release {
    pub(super) const fn new() -> Self {
        Self {
            began: None,
            accesses: 0,
        }
    }
    /// After `mask()`: the release's window begins (m2).
    #[inline(always)]
    pub(super) fn begin(&mut self) {
        self.began = Some(stamp());
        self.accesses = 0;
        STATS
            .releases
            .store(STATS.releases.load(Relaxed).wrapping_add(1), Relaxed);
    }
    /// After each access inside the window.
    #[inline(always)]
    pub(super) fn access(&mut self) {
        if self.began.is_some() {
            count_access(&mut self.accesses);
        }
    }
    /// Before `unmask()`: the window ends (m4).
    #[inline(always)]
    pub(super) fn end(&mut self) {
        if let Some(began) = self.began.take() {
            let cycles = elapsed(began, stamp());
            if cycles > STATS.release_max.load(Relaxed) {
                STATS.release_max.store(cycles, Relaxed);
            }
        }
    }
}

/// One counted access of a release; the stall when it is the chosen one. Out of line (one copy
/// for the many accesses), resident with the monitor.
#[rp1_rt::resident(isram)]
fn count_access(accesses: &mut u32) {
    *accesses += 1;
    if STATS.stop_after.load(Relaxed) == *accesses {
        STATS.stop_after.store(0, Relaxed);
        stall(*accesses);
    }
}

/// The monitor core stops (PRIMASK is set) for `stall_us`, then goes on.
#[inline(always)]
fn stall(access: u32) {
    let began = crate::read(crate::TIMER_RAWL);
    STATS.stall_began.store(began, Relaxed);
    STATS.stopped_at.store(access, Relaxed);
    let limit = STATS.stall_us.load(Relaxed);
    while crate::read(crate::TIMER_RAWL).wrapping_sub(began) < limit {}
    STATS
        .stall_ended
        .store(crate::read(crate::TIMER_RAWL), Relaxed);
}

/// FORCE from the calling context, for measuring W.
///
/// # Safety
/// The lab image only, with its generated table.
#[inline(always)]
pub unsafe fn force(table: &'static super::Table) {
    rp1_proto::safety::gate::force(&mut super::io::Hw(()), &table.pins);
}

/// The reason the monitor last recorded (`lease::Reason` as a word).
pub fn trip_reason() -> u32 {
    super::io::load(super::io::Word::TripReason)
}
