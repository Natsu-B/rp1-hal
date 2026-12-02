//! P1: the SysTick exception of A1 on hardware, on the core that runs these rows.
//!
//! Every value here is in the core's own DSRAM (each core has its own copy), written by one
//! context: the SysTick handler writes the `T_*` words, the spinner (an alarm line pended by
//! software, never armed) writes the `S_*` words, the thread reads them.
//!
//! The entry delay of a tick is read from SysTick itself: the handler's first access reads
//! SYST_CVR, and `RVR - CVR` is the number of clk_sys cycles since the counter reloaded, which
//! is the cycle after the exception became pending (±1 cycle).
use crate::regs::*;
use crate::rp1;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::{clocks::Clocks, fugit::ExtU32, log, systick::SysTick};
use rp1_rt::interrupt::{Line, Priority, priority::encode};

/// RATE: period and window (HW-BOUNDS.md P1-RATE).
pub const RATE_PERIOD_US: u32 = 1_000;
pub const RATE_WINDOW_US: u32 = 1_000_000;
/// The other rows tick every 100 µs (20,000 cycles at 200 MHz).
pub const PERIOD_US: u32 = 100;
pub const TRIALS: u32 = 10;
/// HOLDOFF / PRIMASK: how long the blocking context keeps the tick pending.
pub const HOLD_US: u32 = 10;
/// Between trials, so that the blocking contexts stay far inside the SCMI budget
/// (docs/interrupts.md: at most 2.5 ms of blocking in any 10 ms).
pub const GAP_US: u32 = 2_000;

static T_COUNT: AtomicU32 = AtomicU32::new(0);
static T_FIRST_US: AtomicU32 = AtomicU32::new(0);
static T_LAST_US: AtomicU32 = AtomicU32::new(0);
static T_INT_MIN: AtomicU32 = AtomicU32::new(u32::MAX);
static T_INT_MAX: AtomicU32 = AtomicU32::new(0);
static T_DELAY_LAST: AtomicU32 = AtomicU32::new(0);
static T_DELAY_MAX: AtomicU32 = AtomicU32::new(0);
static T_IPSR: AtomicU32 = AtomicU32::new(0);

const MODE_PREEMPT: u32 = 1;
const MODE_HOLD: u32 = 2;
static S_MODE: AtomicU32 = AtomicU32::new(0);
static S_RUNS: AtomicU32 = AtomicU32::new(0);
static S_OK: AtomicU32 = AtomicU32::new(0);
static S_DELAY: AtomicU32 = AtomicU32::new(0);
static S_IPSR: AtomicU32 = AtomicU32::new(0);

/// This core's SysTick handler.
#[inline(always)]
pub fn on_tick() {
    let cvr = read(SYST_CVR);
    let rvr = read(SYST_RVR);
    let now = now_us();
    let n = T_COUNT.load(Relaxed);
    if n == 0 {
        T_FIRST_US.store(now, Relaxed);
    } else {
        let interval = now.wrapping_sub(T_LAST_US.load(Relaxed));
        T_INT_MIN.store(T_INT_MIN.load(Relaxed).min(interval), Relaxed);
        T_INT_MAX.store(T_INT_MAX.load(Relaxed).max(interval), Relaxed);
    }
    let delay = rvr.wrapping_sub(cvr) & 0xff_ffff;
    T_LAST_US.store(now, Relaxed);
    T_DELAY_LAST.store(delay, Relaxed);
    T_DELAY_MAX.store(T_DELAY_MAX.load(Relaxed).max(delay), Relaxed);
    T_IPSR.store(ipsr(), Relaxed);
    T_COUNT.store(n + 1, Relaxed);
}

pub fn count() -> u32 {
    T_COUNT.load(Relaxed)
}

fn pending() -> bool {
    read(ICSR) & PENDSTSET != 0
}

/// Until this core's SysTick is pending, at most `limit_us`.
fn until_pending(limit_us: u32) -> bool {
    let start = now_us();
    while !pending() {
        if now_us().wrapping_sub(start) > limit_us {
            return false;
        }
    }
    true
}

/// The spinner: an alarm line of this core, pended by software at the row's priority.
#[inline(always)]
pub fn on_spinner() {
    S_IPSR.store(ipsr(), Relaxed);
    match S_MODE.load(Relaxed) {
        MODE_PREEMPT => {
            // Spin until a tick has run inside this handler, at most 3 periods.
            let before = count();
            let start = now_us();
            let mut ok = 0;
            while now_us().wrapping_sub(start) <= 3 * PERIOD_US {
                if count() != before {
                    ok = 1;
                    break;
                }
            }
            S_DELAY.store(T_DELAY_LAST.load(Relaxed), Relaxed);
            S_OK.store(ok, Relaxed);
        }
        MODE_HOLD => S_OK.store(u32::from(hold()), Relaxed),
        _ => S_OK.store(0, Relaxed),
    }
    S_RUNS.store(S_RUNS.load(Relaxed) + 1, Relaxed);
}

/// Wait for the tick to be pending, keep it pending for `HOLD_US`; true if it stayed pending
/// and did not run.
#[inline(always)]
fn hold() -> bool {
    if !until_pending(2 * PERIOD_US) {
        return false;
    }
    let before = count();
    wait_us(HOLD_US);
    count() == before && pending()
}

/// Stop the counter and clear a pending tick, then reset the handler's record.
fn quiet<const C: u8>(systick: &mut SysTick<C>) {
    systick.stop();
    mask();
    write(ICSR, PENDSTCLR);
    unmask();
    T_COUNT.store(0, Relaxed);
    T_INT_MIN.store(u32::MAX, Relaxed);
    T_INT_MAX.store(0, Relaxed);
    T_DELAY_MAX.store(0, Relaxed);
    T_DELAY_LAST.store(0, Relaxed);
    T_IPSR.store(0, Relaxed);
}

fn wait_count(target: u32, limit_us: u32) -> bool {
    let start = now_us();
    while count() < target {
        if now_us().wrapping_sub(start) > limit_us {
            return false;
        }
    }
    true
}

pub struct Group {
    pub rows: u32,
    pub passed: u32,
}

impl Group {
    fn row(&mut self, pass: bool) -> u8 {
        self.rows += 1;
        self.passed += u32::from(pass);
        u8::from(pass)
    }
}

/// The P1 rows on core `C` with its alarm line `IRQ` as the spinner.
pub fn group<const C: u8, const IRQ: u8>(
    systick: &mut SysTick<C>,
    line: &mut Line<IRQ>,
    clocks: &Clocks,
) -> Group {
    let mut g = Group { rows: 0, passed: 0 };
    let clk_hz = clocks.sys().raw();
    // Cycles of clk_sys per µs; the bounds of HW-BOUNDS.md assume 200.
    let per_us = clk_hz / 1_000_000;
    line.disable();
    line.unpend();
    quiet(systick);
    rate(&mut g, systick, clocks, clk_hz);
    for prio in 3..=7 {
        preempt(&mut g, systick, line, clocks, prio);
    }
    for prio in 0..=1 {
        holdoff(&mut g, systick, line, clocks, prio, per_us);
    }
    primask(&mut g, systick, clocks, per_us);
    stop(&mut g, systick, clocks);
    stop_pending(&mut g, systick, clocks);
    line.disable();
    line.set_priority(Priority::default());
    quiet(systick);
    log!(
        "S1P_TICK_END core={C} rows={} passed={} pass={}\n",
        g.rows,
        g.passed,
        u8::from(g.rows == g.passed)
    )
    .ok();
    g
}

/// P1-RATE: ticks counted over a window measured with the TIMER, every interval, the entry delay.
fn rate<const C: u8>(g: &mut Group, systick: &mut SysTick<C>, clocks: &Clocks, clk_hz: u32) {
    quiet(systick);
    let shpr3 = read8(SHPR3_SYSTICK);
    let started = systick.start(clocks, RATE_PERIOD_US.micros()).is_ok();
    let warm = wait_count(2, 10 * RATE_PERIOD_US);
    let c0 = count();
    let t0 = now_us();
    while now_us().wrapping_sub(t0) < RATE_WINDOW_US {
        core::hint::spin_loop();
    }
    let c1 = count();
    let t1 = now_us();
    systick.stop();
    let (n, window) = (c1 - c0, t1.wrapping_sub(t0));
    let (entries, int_min, int_max) = (count(), T_INT_MIN.load(Relaxed), T_INT_MAX.load(Relaxed));
    let (delay_max, ipsr) = (T_DELAY_MAX.load(Relaxed), T_IPSR.load(Relaxed));
    let slack = RATE_PERIOD_US + 2 + window / 20_000;
    let pass = started
        && warm
        && (n * RATE_PERIOD_US).abs_diff(window) <= slack
        && int_min + 1 + 50 >= RATE_PERIOD_US
        && int_max <= RATE_PERIOD_US + 1 + 50
        && delay_max <= 10_000
        && ipsr == 15
        && u32::from(shpr3) == u32::from(encode(2));
    let pass = g.row(pass);
    log!(
        "S1P_TICK_RATE core={C} pass={pass} clk_hz={clk_hz} period_us={RATE_PERIOD_US} window_us={window} count={n} entries={entries} int_min_us={int_min} int_max_us={int_max} delay_max_cyc={delay_max} ipsr={ipsr} shpr3={shpr3:#x}\n"
    )
    .ok();
    quiet(systick);
}

/// P1-PREEMPT: a tick runs inside a spinning handler of priority `prio` (3..7).
fn preempt<const C: u8, const IRQ: u8>(
    g: &mut Group,
    systick: &mut SysTick<C>,
    line: &mut Line<IRQ>,
    clocks: &Clocks,
    prio: u8,
) {
    quiet(systick);
    line.disable();
    line.set_priority(Priority::new(prio).unwrap());
    let ipr = read8(NVIC_IPR + usize::from(IRQ));
    line.enable();
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    let (mut preempted, mut done, mut dmin, mut dmax, mut spin_ipsr) = (0, 0, u32::MAX, 0, 0);
    for trial in 0..TRIALS {
        wait_us(GAP_US + trial * 37 % PERIOD_US);
        S_MODE.store(MODE_PREEMPT, Relaxed);
        let runs = S_RUNS.load(Relaxed);
        line.pend();
        let start = now_us();
        while S_RUNS.load(Relaxed) == runs && now_us().wrapping_sub(start) < 1_000 {
            core::hint::spin_loop();
        }
        if S_RUNS.load(Relaxed) == runs {
            continue;
        }
        done += 1;
        spin_ipsr = S_IPSR.load(Relaxed);
        if S_OK.load(Relaxed) == 1 {
            preempted += 1;
            let delay = S_DELAY.load(Relaxed);
            dmin = dmin.min(delay);
            dmax = dmax.max(delay);
        }
    }
    line.disable();
    S_MODE.store(0, Relaxed);
    let pass = started
        && done == TRIALS
        && preempted == TRIALS
        && dmax <= 200
        && ipr == encode(prio)
        && spin_ipsr == 16 + u32::from(IRQ);
    let pass = g.row(pass);
    log!(
        "S1P_TICK_PREEMPT core={C} prio={prio} pass={pass} ipr={ipr:#x} spin_ipsr={spin_ipsr} trials={TRIALS} done={done} preempted={preempted} delay_min_cyc={dmin} delay_max_cyc={dmax}\n"
    )
    .ok();
    quiet(systick);
}

/// The HOLDOFF and PRIMASK bounds of the entry delay of the held tick, in cycles.
fn held_bounds(per_us: u32) -> (u32, u32) {
    ((HOLD_US - 1) * per_us, (HOLD_US + 1) * per_us + 400)
}

/// P1-HOLDOFF: a spinning handler of priority `prio` (0 or 1, written into the NVIC directly:
/// the HAL admits 2..7) keeps the tick pending; the tick runs after it with the hold as delay.
fn holdoff<const C: u8, const IRQ: u8>(
    g: &mut Group,
    systick: &mut SysTick<C>,
    line: &mut Line<IRQ>,
    clocks: &Clocks,
    prio: u8,
    per_us: u32,
) {
    quiet(systick);
    line.disable();
    write8(NVIC_IPR + usize::from(IRQ), encode(prio));
    let ipr = read8(NVIC_IPR + usize::from(IRQ));
    line.enable();
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    let (lo, hi) = held_bounds(per_us);
    let (mut held, mut done, mut inside, mut dmin, mut dmax, mut spin_ipsr) =
        (0, 0, 0, u32::MAX, 0, 0);
    for trial in 0..TRIALS {
        wait_us(GAP_US + trial * 37 % PERIOD_US);
        S_MODE.store(MODE_HOLD, Relaxed);
        let runs = S_RUNS.load(Relaxed);
        line.pend();
        let start = now_us();
        while S_RUNS.load(Relaxed) == runs && now_us().wrapping_sub(start) < 1_000 {
            core::hint::spin_loop();
        }
        if S_RUNS.load(Relaxed) == runs {
            continue;
        }
        done += 1;
        spin_ipsr = S_IPSR.load(Relaxed);
        // The held tick ran between the spinner's exit and this thread.
        let delay = T_DELAY_LAST.load(Relaxed);
        if S_OK.load(Relaxed) == 1 {
            held += 1;
            inside += u32::from((lo..=hi).contains(&delay));
            dmin = dmin.min(delay);
            dmax = dmax.max(delay);
        }
    }
    line.disable();
    S_MODE.store(0, Relaxed);
    let pass = started
        && done == TRIALS
        && held == TRIALS
        && inside == TRIALS
        && ipr == encode(prio)
        && spin_ipsr == 16 + u32::from(IRQ);
    let pass = g.row(pass);
    log!(
        "S1P_TICK_HOLDOFF core={C} prio={prio} pass={pass} ipr={ipr:#x} spin_ipsr={spin_ipsr} trials={TRIALS} done={done} held={held} delay_min_cyc={dmin} delay_max_cyc={dmax} lo={lo} hi={hi}\n"
    )
    .ok();
    quiet(systick);
}

/// P1-PRIMASK: the thread keeps the tick pending under PRIMASK; it runs at the unmask.
fn primask<const C: u8>(g: &mut Group, systick: &mut SysTick<C>, clocks: &Clocks, per_us: u32) {
    quiet(systick);
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    let (lo, hi) = held_bounds(per_us);
    let (mut held, mut inside, mut dmin, mut dmax) = (0, 0, u32::MAX, 0);
    for trial in 0..TRIALS {
        wait_us(GAP_US + trial * 37 % PERIOD_US);
        let ok = rp1_rt::interrupt::__primask_free(hold);
        // The tick runs at the unmask, before this load.
        let delay = T_DELAY_LAST.load(Relaxed);
        if ok {
            held += 1;
            inside += u32::from((lo..=hi).contains(&delay));
            dmin = dmin.min(delay);
            dmax = dmax.max(delay);
        }
    }
    let pass = g.row(started && held == TRIALS && inside == TRIALS);
    log!(
        "S1P_TICK_PRIMASK core={C} pass={pass} trials={TRIALS} held={held} delay_min_cyc={dmin} delay_max_cyc={dmax} lo={lo} hi={hi}\n"
    )
    .ok();
    quiet(systick);
}

/// P1-STOP: `stop()` stops the ticks (at most one already pending runs).
fn stop<const C: u8>(g: &mut Group, systick: &mut SysTick<C>, clocks: &Clocks) {
    quiet(systick);
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    wait_us(10 * PERIOD_US);
    systick.stop();
    let c0 = count();
    let csr = read(SYST_CSR) & 0b111;
    wait_us(10 * PERIOD_US);
    let c1 = count();
    wait_us(10 * PERIOD_US);
    let c2 = count();
    let pass = g.row(started && c0 >= 5 && csr == 0 && c1 - c0 <= 1 && c2 == c1);
    log!(
        "S1P_TICK_STOP core={C} pass={pass} before={c0} csr={csr:#x} extra={} later={}\n",
        c1 - c0,
        c2 - c1
    )
    .ok();
    quiet(systick);
}

/// P1-STOP_PENDING: `stop()` while a tick is pending (under PRIMASK) lets it run once.
fn stop_pending<const C: u8>(g: &mut Group, systick: &mut SysTick<C>, clocks: &Clocks) {
    quiet(systick);
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    wait_us(5 * PERIOD_US);
    mask();
    let was_pending = until_pending(2 * PERIOD_US);
    systick.stop();
    let c0 = count();
    unmask();
    wait_us(10 * PERIOD_US);
    let c1 = count();
    let pass = g.row(started && was_pending && c1 - c0 == 1);
    log!(
        "S1P_TICK_STOP_PENDING core={C} pass={pass} pending={} ran={}\n",
        u8::from(was_pending),
        c1 - c0
    )
    .ok();
    quiet(systick);
}

/// P1-WARM control (proc1): a SysTick pended under PRIMASK and not cleared is taken once at the
/// unmask, so the warm row's stimulus is a real pending tick.
pub fn warm_control<const C: u8>(systick: &mut SysTick<C>) -> bool {
    quiet(systick);
    mask();
    write(ICSR, PENDSTSET);
    let set = pending();
    let c0 = count();
    unmask();
    wait_us(100);
    let taken = count() - c0;
    let pass = set && taken == 1;
    log!(
        "S1P_TICK_WARM_CONTROL core={C} pass={} pending={} taken={taken}\n",
        u8::from(pass),
        u8::from(set)
    )
    .ok();
    quiet(systick);
    pass
}

/// Start SysTick with its exception and leave it pending, PRIMASK set (the warm row's state).
pub fn leave_pending<const C: u8>(systick: &mut SysTick<C>, clocks: &Clocks) -> bool {
    mask();
    let started = systick.start(clocks, PERIOD_US.micros()).is_ok();
    write(ICSR, PENDSTSET);
    started && pending() && read(SYST_CSR) & 0b11 == 0b11
}
