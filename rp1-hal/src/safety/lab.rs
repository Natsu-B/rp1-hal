//! Lab instrumentation of the safety outputs (`test-hooks`; products never enable it).
//!
//! Two clocks, both independent of the SysTick that is measured: TIMER (µs) for the entry of
//! each tick against its schedule, and each core's DWT cycle counter (clk_sys cycles) for the
//! short windows (a release's PRIMASK window W_r, a FORCE W). Counts and maxima belong to the
//! window the lab's thread names in [`Stats::window`] (normal load, fault injection): a tick
//! that sees a new window starts its own counts again, so each word keeps one writer.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const DEMCR: usize = 0xe000_edfc;
const DEMCR_TRCENA: u32 = 1 << 24;
const DWT_CTRL: usize = 0xe000_1000;
const DWT_CYCCNT: usize = 0xe000_1004;

/// One core's ticks in the current window.
pub struct Ticks {
    /// The window these counts belong to.
    pub window: AtomicU32,
    pub ticks: AtomicU32,
    /// Due ticks that never ran (SysTick keeps one pending tick).
    pub missed: AtomicU32,
    /// The largest delay, µs, from a tick's due time to its handler's first TIMER read
    /// (M for the monitor, M' for the backstop).
    pub delay_max_us: AtomicU32,
    /// The largest amount, µs, by which a handler ran before its due time: the schedule's
    /// anchoring error (expected 0..1).
    pub early_max_us: AtomicU32,
}
impl Ticks {
    const fn new() -> Self {
        Self {
            window: AtomicU32::new(0),
            ticks: AtomicU32::new(0),
            missed: AtomicU32::new(0),
            delay_max_us: AtomicU32::new(0),
            early_max_us: AtomicU32::new(0),
        }
    }
}

/// The monitor's releases in the current window (W_r, DWT cycles).
pub struct Releases {
    pub window: AtomicU32,
    pub count: AtomicU32,
    pub min_cycles: AtomicU32,
    pub max_cycles: AtomicU32,
    /// Releases whose PRIMASK window forced the pins (a report seen at m2 or m4).
    pub forced_m2: AtomicU32,
    pub forced_m4: AtomicU32,
}

/// What the lab image reads. Each word has one writer: the lab's thread for `window`,
/// `stop_after`, `stall_us`; the monitor for the rest, except `ticks[1]` (the backstop).
pub struct Stats {
    pub window: AtomicU32,
    /// The monitor (index 0) and the backstop (1).
    pub ticks: [Ticks; 2],
    pub releases: Releases,
    /// Stimulus: stall the monitor core with PRIMASK set for `stall_us` right after access
    /// number `stop_after` of the next release (1 = the first access after setting PRIMASK).
    /// 0 = off; the monitor clears it when it fires.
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
    window: AtomicU32::new(0),
    ticks: [Ticks::new(), Ticks::new()],
    releases: Releases {
        window: AtomicU32::new(0),
        count: AtomicU32::new(0),
        min_cycles: AtomicU32::new(0),
        max_cycles: AtomicU32::new(0),
        forced_m2: AtomicU32::new(0),
        forced_m4: AtomicU32::new(0),
    },
    stop_after: AtomicU32::new(0),
    stall_us: AtomicU32::new(0),
    stall_began: AtomicU32::new(0),
    stall_ended: AtomicU32::new(0),
    stopped_at: AtomicU32::new(0),
};

/// This core's next due tick (TIMER µs), in its own DSRAM.
#[rp1_rt::resident]
static mut DUE: u64 = 0;

/// Before this core's SysTick starts with `period_us`: the cycle counter on, the schedule's
/// anchor. The anchor is read before the counter starts, so a delay is never under-counted.
pub(super) fn start(period_us: u32) {
    crate::write(DEMCR, crate::read(DEMCR) | DEMCR_TRCENA);
    crate::write(DWT_CTRL, crate::read(DWT_CTRL) | 1);
    let due = super::io::now_us() + u64::from(period_us);
    unsafe { *core::ptr::addr_of_mut!(DUE) = due };
}

/// The DWT cycle counter of this core (wraps every 21 s at 200 MHz).
#[inline(always)]
pub fn cycles() -> u32 {
    crate::read(DWT_CYCCNT)
}

/// At a tick's entry: `which` 0 = monitor, 1 = backstop.
#[inline(always)]
pub(super) fn on_tick(which: usize, period_us: u32) {
    let now = super::io::now_us();
    let t = &STATS.ticks[which];
    fresh_window(
        &t.window,
        &[&t.ticks, &t.missed, &t.delay_max_us, &t.early_max_us],
    );
    let due = unsafe { &mut *core::ptr::addr_of_mut!(DUE) };
    let period = u64::from(period_us);
    if now < *due {
        raise(&t.early_max_us, (*due - now) as u32);
    } else {
        let mut late = now - *due;
        // The ticks that came due while this one waited ran as nothing: SysTick keeps one.
        while late >= period {
            late -= period;
            *due += period;
            t.missed
                .store(t.missed.load(Relaxed).wrapping_add(1), Relaxed);
        }
        raise(&t.delay_max_us, late as u32);
    }
    *due += period;
    t.ticks
        .store(t.ticks.load(Relaxed).wrapping_add(1), Relaxed);
}

/// Restart `counts` when the lab's thread named a new window.
#[inline(always)]
fn fresh_window(window: &AtomicU32, counts: &[&AtomicU32]) {
    let current = STATS.window.load(Relaxed);
    if window.load(Relaxed) != current {
        for count in counts {
            count.store(0, Relaxed);
        }
        window.store(current, Relaxed);
    }
}

#[inline(always)]
fn raise(max: &AtomicU32, value: u32) {
    if value > max.load(Relaxed) {
        max.store(value, Relaxed);
    }
}

/// The monitor's PRIMASK window of a release, counted in accesses.
pub(super) struct Release {
    began: Option<u32>,
    accesses: u32,
    /// A RUN word was stored in this window, and a SAFE word of EN after it or before it.
    run: bool,
    forced: Option<bool>,
    /// The lab stalled this window: it is no W_r.
    stalled: bool,
}
impl Release {
    pub(super) const fn new() -> Self {
        Self {
            began: None,
            accesses: 0,
            run: false,
            forced: None,
            stalled: false,
        }
    }
    /// After `mask()`: the release's window begins (m2).
    #[inline(always)]
    pub(super) fn begin(&mut self) {
        self.began = Some(cycles());
        self.accesses = 0;
        self.run = false;
        self.forced = None;
        self.stalled = false;
    }
    /// After each access inside the window.
    #[inline(always)]
    pub(super) fn access(&mut self) {
        if self.began.is_some() && count_access(&mut self.accesses) {
            self.stalled = true;
        }
    }
    /// A register store inside the window: RUN words, or the FORCE of a failed check
    /// (m2 before any RUN word, m4 after them).
    #[inline(always)]
    pub(super) fn stored(&mut self, value: u32, enable: rp1_proto::safety::gate::SafePin) {
        if self.began.is_some() {
            if value == enable.safe_ctrl() {
                self.forced.get_or_insert(self.run);
            } else if value == enable.run_ctrl() {
                self.run = true;
            }
        }
    }
    /// Before `unmask()`: the window ends (m4). A window with an injected stall is no W_r.
    #[inline(always)]
    pub(super) fn end(&mut self) {
        let Some(began) = self.began.take() else {
            return;
        };
        let r = &STATS.releases;
        fresh_window(
            &r.window,
            &[
                &r.count,
                &r.min_cycles,
                &r.max_cycles,
                &r.forced_m2,
                &r.forced_m4,
            ],
        );
        match self.forced {
            Some(true) => r.forced_m4.store(r.forced_m4.load(Relaxed) + 1, Relaxed),
            Some(false) => r.forced_m2.store(r.forced_m2.load(Relaxed) + 1, Relaxed),
            None => {}
        }
        if self.stalled {
            return;
        }
        let window = cycles().wrapping_sub(began);
        let count = r.count.load(Relaxed);
        if count == 0 || window < r.min_cycles.load(Relaxed) {
            r.min_cycles.store(window, Relaxed);
        }
        raise(&r.max_cycles, window);
        r.count.store(count + 1, Relaxed);
    }
}

/// One counted access of a release; the stall when it is the chosen one (then true). Out of
/// line (one copy for the many accesses), resident with the monitor.
#[rp1_rt::resident(isram)]
fn count_access(accesses: &mut u32) -> bool {
    *accesses += 1;
    if STATS.stop_after.load(Relaxed) != *accesses {
        return false;
    }
    STATS.stop_after.store(0, Relaxed);
    stall(*accesses);
    true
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

/// The monitor's record of the last trip.
pub fn last_trip() -> Option<super::Trip> {
    super::read_trip()
}
