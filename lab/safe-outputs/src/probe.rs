//! The lab's instrumentation of the safety outputs' monitor and backstop, through rp1-hal's
//! `test-hooks` seam (`rp1_hal::safety::probe`). The generated SysTick handlers and starts call
//! [`monitor_tick`], [`backstop_tick`], [`start_monitor`] and [`start_backstop`] instead of
//! rp1-hal's (build.rs).
//!
//! Two counters. TIMER (µs, independent of SysTick) times the entry of each tick against its
//! schedule (M, M'). The short windows (a release's PRIMASK window W_r, a FORCE W) are cycle
//! stamps of the core's own SysTick current value: RP1's M3 has no DWT cycle counter
//! (DWT_CTRL.NOCYCCNT is set, HW). In a [safety] image that SysTick runs the monitor or the
//! backstop with RELOAD = S cycles, and a window far shorter than S has one length modulo the
//! reload ([`elapsed`]); [`stamp_pair_cost`] measures what a pair of stamps adds. Counts and maxima belong to the
//! window the lab's thread names in [`Stats::window`] (normal load, fault injection): a tick
//! that sees a new window starts its own counts again, so each word keeps one writer.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::safety::{
    Table,
    probe::{self, Probe},
};

const SYST_RVR: usize = 0xe000_e014;
const SYST_CVR: usize = 0xe000_e018;
const TIMER_RAWL: usize = 0x400a_c028;

#[inline(always)]
fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

/// The monitor's SysTick: [`on_tick`], the tick with its release window counted, [`tick_end`].
///
/// # Safety
/// As `rp1_hal::safety::__monitor_tick`, from the generated handler.
#[inline(always)]
pub unsafe fn monitor_tick(table: &'static Table) {
    on_tick(0, probe::period_us(table));
    let mut release = Release::new(table);
    unsafe { probe::monitor_tick::<0>(table, &mut release) };
    tick_end(0);
}

/// The backstop's SysTick between [`on_tick`] and [`tick_end`].
///
/// # Safety
/// As `rp1_hal::safety::__backstop_tick`, from the generated handler.
#[inline(always)]
pub unsafe fn backstop_tick(table: &'static Table) {
    on_tick(1, probe::period_us(table));
    unsafe { rp1_hal::safety::__backstop_tick(table) };
    tick_end(1);
}

/// The monitor's start, after this core's schedule anchor ([`start`]).
///
/// # Safety
/// As `rp1_hal::safety::__start_monitor`, from the generated resources.
pub unsafe fn start_monitor(table: &'static Table) {
    start(probe::period_us(table));
    unsafe { rp1_hal::safety::__start_monitor(table) };
}

/// The backstop's start, after this core's schedule anchor ([`start`]).
///
/// # Safety
/// As `rp1_hal::safety::__start_backstop`, from the generated resources.
pub unsafe fn start_backstop(table: &'static Table, core: u8) {
    start(probe::period_us(table));
    unsafe { rp1_hal::safety::__start_backstop(table, core) };
}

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
    /// The largest delay in SysTick cycles from the counter's wrap (the due time as SysTick
    /// sees it) to the handler's first read: M or M' without the TIMER schedule.
    pub latency_max_cycles: AtomicU32,
    /// The largest span of a handler, cycles, from its first read to its last (this core's
    /// interrupt hold-off by the tick).
    pub span_max_cycles: AtomicU32,
    /// How far, µs, the TIMER schedule's delay was above / below the SysTick latency: a
    /// schedule that drifted from SysTick (expected 0..1 both).
    pub anchor_over_us: AtomicU32,
    pub anchor_under_us: AtomicU32,
}
impl Ticks {
    const fn new() -> Self {
        Self {
            window: AtomicU32::new(0),
            ticks: AtomicU32::new(0),
            missed: AtomicU32::new(0),
            delay_max_us: AtomicU32::new(0),
            early_max_us: AtomicU32::new(0),
            latency_max_cycles: AtomicU32::new(0),
            span_max_cycles: AtomicU32::new(0),
            anchor_over_us: AtomicU32::new(0),
            anchor_under_us: AtomicU32::new(0),
        }
    }
}

/// The monitor's releases in the current window (SysTick cycles, with the stamps' cost). A
/// window without a stall is counted once: as W_r if it forced nothing, else by where it forced.
pub struct Releases {
    pub window: AtomicU32,
    /// Windows that forced nothing (W_r).
    pub count: AtomicU32,
    pub min_cycles: AtomicU32,
    pub max_cycles: AtomicU32,
    /// Windows that forced the pins at m2 (a report seen before the RUN words) and at m4
    /// (after them), and the longest of each.
    pub forced_m2: AtomicU32,
    pub m2_max_cycles: AtomicU32,
    pub forced_m4: AtomicU32,
    pub m4_max_cycles: AtomicU32,
    /// The longest time from an m4 window's start to its store of EN's SAFE word: the most
    /// that EN's RUN word can have stood inside a window.
    pub m4_enable_max_cycles: AtomicU32,
    /// The last release window: TIMER µs of its tick's entry and of its end, and the windows
    /// so far (never restarted), for the owner to place its trips.
    pub entry_us: AtomicU32,
    pub end_us: AtomicU32,
    pub windows: AtomicU32,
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
    /// 1 if the stalled window had stored EN's RUN word before the stall. What the core did
    /// decides which bound applies, not stamps a few µs apart.
    pub stopped_after_run: AtomicU32,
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
        m2_max_cycles: AtomicU32::new(0),
        forced_m4: AtomicU32::new(0),
        m4_max_cycles: AtomicU32::new(0),
        m4_enable_max_cycles: AtomicU32::new(0),
        entry_us: AtomicU32::new(0),
        end_us: AtomicU32::new(0),
        windows: AtomicU32::new(0),
    },
    stop_after: AtomicU32::new(0),
    stall_us: AtomicU32::new(0),
    stall_began: AtomicU32::new(0),
    stall_ended: AtomicU32::new(0),
    stopped_at: AtomicU32::new(0),
    stopped_after_run: AtomicU32::new(0),
};

/// This core's next due tick (TIMER µs), in its own DSRAM.
#[rp1_rt::resident]
static mut DUE: u64 = 0;
/// The current tick's entry on this core: its SysTick stamp and TIMER µs.
#[rp1_rt::resident]
static mut ENTRY: (u32, u32) = (0, 0);
/// SysTick cycles per µs: clk_sys, the only rate v0.1 accepts.
const CYCLES_PER_US: u32 = 200;

/// Before this core's SysTick starts with `period_us`: the schedule's first anchor, read before
/// the counter starts, so a delay is never under-counted. Each window anchors again at its
/// first tick ([`on_tick`]).
fn start(period_us: u32) {
    let due = probe::now_us() + u64::from(period_us);
    unsafe { *core::ptr::addr_of_mut!(DUE) = due };
}

/// This core's SysTick current value: a cycle stamp (it counts down).
#[inline(always)]
pub fn stamp() -> u32 {
    read(SYST_CVR)
}

/// Cycles from stamp `earlier` to stamp `later`, less than one SysTick period apart: the counter
/// counts down from RELOAD and wraps to it.
#[inline(always)]
pub fn elapsed(earlier: u32, later: u32) -> u32 {
    let reload = read(SYST_RVR) & 0x00ff_ffff;
    if earlier >= later {
        earlier - later
    } else {
        earlier + reload + 1 - later
    }
}

/// (min, max) cycles of 256 stamp pairs with nothing between, under PRIMASK, from ISRAM like the
/// samplers it calibrates: the stamps' own share of every window.
#[rp1_rt::isram]
pub fn stamp_pair_cost() -> (u32, u32) {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..256 {
        let cycles = rp1_rt::interrupt::__primask_free(|| {
            let began = stamp();
            elapsed(began, stamp())
        });
        min = min.min(cycles);
        max = max.max(cycles);
    }
    (min, max)
}

/// At a tick's entry: `which` 0 = monitor, 1 = backstop. Only the stamps are inline; the
/// bookkeeping runs from resident SRAM, out of the handlers' ISRAM.
#[inline(always)]
fn on_tick(which: usize, period_us: u32) {
    let entry = stamp();
    let now = probe::now_us();
    record_tick(which, period_us, entry, now);
}

#[rp1_rt::resident]
fn record_tick(which: usize, period_us: u32, entry: u32, now: u64) {
    // The counter wrapped to RELOAD at the due time and counts down since.
    let latency = (read(SYST_RVR).wrapping_sub(entry)) & 0x00ff_ffff;
    let t = &STATS.ticks[which];
    let fresh = fresh_window(
        &t.window,
        &[
            &t.ticks,
            &t.missed,
            &t.delay_max_us,
            &t.early_max_us,
            &t.latency_max_cycles,
            &t.span_max_cycles,
            &t.anchor_over_us,
            &t.anchor_under_us,
        ],
    );
    let due = unsafe { &mut *core::ptr::addr_of_mut!(DUE) };
    if fresh {
        // A window's schedule starts at its first tick's own wrap (TIMER now less the SysTick
        // latency). The anchor of `start` is not enough: the monitor starts before
        // `platform::prepare` moves clk_sys from XOSC (50 MHz) to 200 MHz, so its first
        // periods are longer than S and leave a fixed offset (HW 2026-12-04: 123 µs on proc0).
        *due = now - u64::from(latency / CYCLES_PER_US);
    }
    let period = u64::from(period_us);
    let delay = if now < *due {
        let early = *due - now;
        raise(&t.early_max_us, early as u32);
        -(early as i64)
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
        late as i64
    };
    *due += period;
    raise(&t.latency_max_cycles, latency);
    let anchor = delay - i64::from(latency / CYCLES_PER_US);
    if anchor > 0 {
        raise(&t.anchor_over_us, anchor as u32);
    } else {
        raise(&t.anchor_under_us, anchor.unsigned_abs() as u32);
    }
    unsafe { *core::ptr::addr_of_mut!(ENTRY) = (entry, now as u32) };
    t.ticks
        .store(t.ticks.load(Relaxed).wrapping_add(1), Relaxed);
}

/// The calling core's tick count (the monitor's on its core) and the TIMER µs at its last tick's
/// entry, read without a tick in between. From the thread.
pub fn last_tick(which: usize) -> (u32, u32) {
    let ticks = &STATS.ticks[which].ticks;
    loop {
        let count = ticks.load(Relaxed);
        let (_, entry_us) = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(ENTRY)) };
        if ticks.load(Relaxed) == count {
            return (count, entry_us);
        }
    }
}

/// At a tick's end: its span from [`on_tick`].
#[inline(always)]
fn tick_end(which: usize) {
    let (entry, _) = unsafe { *core::ptr::addr_of!(ENTRY) };
    raise(&STATS.ticks[which].span_max_cycles, elapsed(entry, stamp()));
}

/// Restart `counts` when the lab's thread named a new window; whether it did.
#[inline(always)]
fn fresh_window(window: &AtomicU32, counts: &[&AtomicU32]) -> bool {
    let current = STATS.window.load(Relaxed);
    if window.load(Relaxed) == current {
        return false;
    }
    for count in counts {
        count.store(0, Relaxed);
    }
    window.store(current, Relaxed);
    true
}

#[inline(always)]
fn raise(max: &AtomicU32, value: u32) {
    if value > max.load(Relaxed) {
        max.store(value, Relaxed);
    }
}

/// The monitor's PRIMASK window of a release, counted in accesses: the probe of one tick.
struct Release {
    table: &'static Table,
    began: Option<u32>,
    accesses: u32,
    /// A RUN word was stored in this window, and a SAFE word of EN after it or before it.
    run: bool,
    forced: Option<bool>,
    /// The stamp of the store of EN's SAFE word that forced after the RUN words (m4).
    enable_forced: u32,
    /// The lab stalled this window: it is no W_r.
    stalled: bool,
}
impl Release {
    const fn new(table: &'static Table) -> Self {
        Self {
            table,
            began: None,
            accesses: 0,
            run: false,
            forced: None,
            enable_forced: 0,
            stalled: false,
        }
    }
    /// After `mask()`: the release's window begins (m2).
    #[inline(always)]
    fn begin(&mut self) {
        self.began = Some(stamp());
        self.accesses = 0;
        self.run = false;
        self.forced = None;
        self.stalled = false;
    }
    /// After each access inside the window.
    #[inline(always)]
    fn access(&mut self) {
        if self.began.is_some() && count_access(self) {
            self.stalled = true;
        }
    }
    /// A store of EN's CTRL inside the window: RUN words, or the FORCE of a failed check
    /// (m2 before any RUN word, m4 after them).
    #[inline(always)]
    fn enable_stored(&mut self, value: u32, enable: rp1_proto::safety::gate::SafePin) {
        if self.began.is_some() {
            if value == enable.safe_ctrl() {
                if self.forced.is_none() && self.run {
                    self.enable_forced = stamp();
                }
                self.forced.get_or_insert(self.run);
            } else if value == enable.run_ctrl() {
                self.run = true;
            }
        }
    }
    /// Before `unmask()`: the window ends (m4), stamped before its bookkeeping, which runs from
    /// resident SRAM. A window with an injected stall is no W_r.
    #[inline(always)]
    fn end(&mut self) {
        let ended = stamp();
        if let Some(began) = self.began.take() {
            record_release(self, began, ended);
        }
    }
}

impl Probe for Release {
    #[inline(always)]
    fn accessed(&mut self) {
        self.access();
    }
    #[inline(always)]
    fn stored(&mut self, addr: u32, value: u32) {
        let enable = probe::enable(self.table);
        if addr == enable.ctrl() {
            self.enable_stored(value, enable);
        }
    }
    // The monitor masks only in a release (m2..m4).
    #[inline(always)]
    fn masked(&mut self) {
        self.begin();
    }
    #[inline(always)]
    fn unmasking(&mut self) {
        self.end();
    }
}

#[rp1_rt::resident]
fn record_release(release: &Release, began: u32, ended: u32) {
    let r = &STATS.releases;
    fresh_window(
        &r.window,
        &[
            &r.count,
            &r.min_cycles,
            &r.max_cycles,
            &r.forced_m2,
            &r.m2_max_cycles,
            &r.forced_m4,
            &r.m4_max_cycles,
            &r.m4_enable_max_cycles,
        ],
    );
    let window = elapsed(began, ended);
    // A stalled window is counted where it forced, but its length is no W_r.
    let length = if release.stalled { 0 } else { window };
    match release.forced {
        Some(true) => {
            r.forced_m4.store(r.forced_m4.load(Relaxed) + 1, Relaxed);
            raise(&r.m4_max_cycles, length);
            if !release.stalled {
                raise(
                    &r.m4_enable_max_cycles,
                    elapsed(began, release.enable_forced),
                );
            }
        }
        Some(false) => {
            r.forced_m2.store(r.forced_m2.load(Relaxed) + 1, Relaxed);
            raise(&r.m2_max_cycles, length);
        }
        None if !release.stalled => {
            let count = r.count.load(Relaxed);
            if count == 0 || window < r.min_cycles.load(Relaxed) {
                r.min_cycles.store(window, Relaxed);
            }
            raise(&r.max_cycles, window);
            r.count.store(count + 1, Relaxed);
        }
        None => {}
    }
    // After the window's last stamp: not part of W_r.
    let (_, entry_us) = unsafe { *core::ptr::addr_of!(ENTRY) };
    r.entry_us.store(entry_us, Relaxed);
    r.end_us.store(read(TIMER_RAWL), Relaxed);
    r.windows
        .store(r.windows.load(Relaxed).wrapping_add(1), Relaxed);
}

/// One counted access of a release; the stall when it is the chosen one (then true). Out of
/// line (one copy for the many accesses), resident with the monitor.
#[rp1_rt::resident(isram)]
fn count_access(release: &mut Release) -> bool {
    release.accesses += 1;
    if STATS.stop_after.load(Relaxed) != release.accesses {
        return false;
    }
    STATS.stop_after.store(0, Relaxed);
    STATS
        .stopped_after_run
        .store(u32::from(release.run), Relaxed);
    stall(release.accesses);
    true
}

/// The monitor core stops (PRIMASK is set) for `stall_us`, then goes on.
#[inline(always)]
fn stall(access: u32) {
    let began = read(TIMER_RAWL);
    STATS.stall_began.store(began, Relaxed);
    STATS.stopped_at.store(access, Relaxed);
    let limit = STATS.stall_us.load(Relaxed);
    while read(TIMER_RAWL).wrapping_sub(began) < limit {}
    STATS.stall_ended.store(read(TIMER_RAWL), Relaxed);
}

/// FORCE from the calling context, for measuring W.
///
/// # Safety
/// This image only, with its generated table.
#[inline(always)]
pub unsafe fn force(table: &'static Table) {
    unsafe { probe::force(table) };
}
