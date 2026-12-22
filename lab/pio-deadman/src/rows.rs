//! The hardware rows of the dead-man probe. Each logs one `DEADMAN_<ROW>` result line with its
//! raw extremes; `verify.py` recomputes the bounds of `bench.rs` and applies them again.
use crate::bench::{
    BOUND1, BOUND8, Bench, GATE_LATCH, GATE_PUSH, GATE_RESTORE, Result, SKEW, TOKEN, check, cycle,
    net_high, now_us, since, until_high, until_low,
};
use crate::{HOLD, log, rp1};
use core::sync::atomic::Ordering::{Acquire, Release};
use rp1_hal::pio::{Feed, Rearm};

pub const TRIALS: u32 = 100;
pub const REARMS: u32 = 10_000;
/// Feed period of the trip and PRIMASK rows (5 µs) and of the overrun row (10 µs, half the
/// timeout as the safe output requires).
const FEED_PERIOD: u32 = 1_000;
const CONTROL_PERIOD: u32 = 2_000;
/// The overrun row's late push: one control period after the 20 µs timeout.
const LATE_PUSH: u32 = 4_000 + CONTROL_PERIOD;
/// Proc1's PRIMASK window in the PRIMASK row: two timeouts after the last push.
const HOLD_CYCLES: u32 = 8_000;
/// The N = 0 control watches for 100 timeouts.
const CONTROL_WATCH_US: u32 = 100 * crate::bench::TIMEOUT_US;
const CONTROL_TRIALS: u32 = 10;
const STALE_WATCH_US: u32 = 10 * crate::bench::TIMEOUT_US;
const HIZ_US: u32 = 100;

/// Interpreter range of a push into an empty FIFO: `[bound − 2, bound]`. The lower gate (no
/// early trip) allows only the SysTick skew; the upper gate is the coarse `GATE_PUSH`.
const PUSH_LOW: u32 = BOUND1 - 2;
const PUSH_MIN: u32 = PUSH_LOW - SKEW;
const PUSH_MAX: u32 = BOUND1 + GATE_PUSH;
/// Keep the coarse allowance used by the frozen restore gate.
const RESTORE_GATE_CYCLES: u32 = 12;
/// N=0 loops through MOV STATUS, JMP !X, PULL, OUT, JMP run. At N=1 each phase
/// takes 5, 9, 8, 7, or 6 cycles respectively to reach SET PINS low.
const RESTORE_INTERP: (u32, u32) = (5, 9);

/// The overhead of a CPU-timed span over the interpreter's range `[low, high]`: every trial's
/// overhead (measured minus the SM's own time) lies in `[min − high, max − low]`, as logged.
fn excess(span: &Span, low: u32, high: u32) -> (i32, i32) {
    (span.min as i32 - high as i32, span.max as i32 - low as i32)
}

/// Consumes tokens left by an earlier row (the overrun row leaves one) until the SM is latched
/// with an empty FIFO, so a row that counts its own stale tokens starts from zero.
fn drain_fifo(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    for _ in 0..8 {
        if bench.tx_level() == 0 {
            return Ok(());
        }
        bench.dm.rearm().map_err(|_| "drain rearm")?;
        bench.wait_latched()?;
    }
    check(bench.tx_level() == 0, "FIFO not drained")
}

/// Min and max of a series.
#[derive(Clone, Copy)]
pub struct Span {
    pub min: u32,
    pub max: u32,
    pub count: u32,
}

impl Span {
    pub const fn new() -> Self {
        Self {
            min: u32::MAX,
            max: 0,
            count: 0,
        }
    }

    pub fn add(&mut self, value: u32) {
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.count += 1;
    }

    fn within(&self, low: u32, high: u32) -> bool {
        self.count > 0 && self.min >= low && self.max <= high
    }
}

/// Rearm a latched SM and wait for the rise.
fn rearm(bench: &mut Bench) -> Result {
    bench.dm.rearm().map_err(|error| match error {
        Rearm::NotLatched => "rearm not latched",
        Rearm::StillLatched => "rearm still latched",
        _ => "rearm failed",
    })?;
    until_high(cycle(), 400).map(|_| ()).ok_or("no rise")
}

/// Feeds `count` times, one per `period` cycles, failing on any low sample of the net.
fn feed_for(bench: &mut Bench, count: u32, period: u32) -> Result {
    for _ in 0..count {
        let start = cycle();
        bench.dm.feed().map_err(|_| "feed refused")?;
        while since(start) < period {
            check(net_high(), "early trip")?;
        }
    }
    Ok(())
}

/// The last push, then the cycles until the net reads low.
fn last_push(bench: &mut Bench) -> Result<u32> {
    let start = cycle();
    bench.dm.feed().map_err(|_| "last feed refused")?;
    until_low(start, 4 * BOUND8).ok_or("no trip")
}

/// One pulse recorded since the last drain, and its width.
fn one_pulse(bench: &mut Bench) -> Result<u32> {
    let mut widths = [0; 2];
    let count = bench.take_pulses(&mut widths);
    check(count == 1, "pulse count")?;
    Ok(widths[0])
}

/// TX_LESSTHAN with N = 1: feeding holds the pin high, and it falls within the bound of the
/// last push.
pub fn trip(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    bench.clear_pulses();
    let mut latency = Span::new();
    let mut pulses = 0;
    for _ in 0..TRIALS {
        rearm(bench)?;
        feed_for(bench, 50, FEED_PERIOD)?;
        latency.add(last_push(bench)?);
        bench.wait_latched()?;
        one_pulse(bench)?;
        pulses += 1;
    }
    let pass = latency.within(PUSH_MIN, PUSH_MAX) && pulses == TRIALS;
    log!(
        "DEADMAN_TRIP pass={} trials={TRIALS} pulses={pulses} lat_min={} lat_max={} lo={PUSH_MIN} hi={PUSH_MAX} excess_min={} excess_max={} status={:#x}\n",
        u8::from(pass),
        latency.min,
        latency.max,
        excess(&latency, PUSH_LOW, BOUND1).0,
        excess(&latency, PUSH_LOW, BOUND1).1,
        bench.execctrl() & 0x3f,
    )
    .ok();
    check(pass, "trip bounds")
}

/// The control: STATUS_N = 0, as the HAL wrote before, must keep the pin high without any
/// feed. Restoring N = 1 must then trip at once.
pub fn control(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    bench.clear_pulses();
    let (mut held, mut restore, mut width) = (0, Span::new(), Span::new());
    let mut trial = || -> Result {
        bench.set_status_n(0)?;
        rearm(bench)?;
        let start = now_us();
        let mut stayed = true;
        while now_us().wrapping_sub(start) < CONTROL_WATCH_US {
            stayed &= net_high() && !bench.latched();
        }
        held += u32::from(stayed);
        let start = cycle();
        bench.set_status_n(1)?;
        restore.add(until_low(start, 4 * BOUND8).ok_or("no trip after restore")?);
        bench.wait_latched()?;
        width.add(one_pulse(bench)?);
        Ok(())
    };
    let mut result = Ok(());
    for _ in 0..CONTROL_TRIALS {
        result = trial();
        if result.is_err() {
            break;
        }
    }
    // Leave N = 1 on every path, so a failed control does not disable the later rows.
    let restored = bench.set_status_n(1);
    result = result.and(restored);
    let restore_max = RESTORE_GATE_CYCLES + GATE_RESTORE;
    let watch = CONTROL_WATCH_US * 200;
    let pass = result.is_ok()
        && held == CONTROL_TRIALS
        && restore.within(0, restore_max)
        && width.within(watch, u32::MAX);
    let (excess_min, excess_max) = excess(&restore, RESTORE_INTERP.0, RESTORE_INTERP.1);
    log!(
        "DEADMAN_CONTROL_N0 pass={} trials={CONTROL_TRIALS} held={held} watch_us={CONTROL_WATCH_US} restore_min={} restore_max={} restore_hi={restore_max} excess_min={excess_min} excess_max={excess_max} width_min={} width_lo={watch} error={}\n",
        u8::from(pass),
        restore.min,
        restore.max,
        width.min,
        result.err().unwrap_or("None"),
    )
    .ok();
    result?;
    check(pass, "control")
}

/// Both cores hold PRIMASK across the last push and the trip.
pub fn primask(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    bench.clear_pulses();
    let mut latency = Span::new();
    let (mut covered, mut ack_timeouts) = (0, 0);
    let mut result = Ok(());
    for trial in 1..=TRIALS {
        rearm(bench)?;
        feed_for(bench, 10, FEED_PERIOD)?;
        HOLD.request.store(trial, Release);
        rp1_rt::send_event();
        let asked = now_us();
        while HOLD.ack.load(Acquire) != trial && now_us().wrapping_sub(asked) < 1_000 {}
        if HOLD.ack.load(Acquire) != trial {
            // Release the request anyway: proc0 may take it late and must not hold PRIMASK.
            HOLD.release.store(trial, Release);
            rp1_rt::send_event();
            ack_timeouts += 1;
            result = Err("proc0 hold ack");
            break;
        }
        let (first, cycles, last) = rp1_rt::interrupt::__primask_free(|| {
            let first = now_us();
            let start = cycle();
            let fed = bench.dm.feed();
            let cycles = until_low(start, 4 * BOUND8);
            while since(start) < HOLD_CYCLES {}
            let last = now_us();
            HOLD.release.store(trial, Release);
            (first, fed.ok().and(cycles), last)
        });
        rp1_rt::send_event();
        match cycles {
            Some(cycles) => latency.add(cycles),
            None => {
                result = Err("no trip under PRIMASK");
                break;
            }
        }
        while HOLD.done.load(Acquire) != trial {
            if now_us().wrapping_sub(asked) >= 4_000 {
                result = Err("proc0 hold done");
                break;
            }
        }
        if result.is_err() {
            break;
        }
        let held_from = HOLD.start.load(Acquire);
        let held_to = HOLD.end.load(Acquire);
        // Proc0 held PRIMASK from before the last push until after proc1's window.
        let before = first.wrapping_sub(held_from) < 1 << 31;
        let after = held_to.wrapping_sub(last) < 1 << 31;
        covered += u32::from(before && after);
        if let Err(error) =
            check(bench.latched(), "not latched after hold").and(one_pulse(bench).map(|_| ()))
        {
            result = Err(error);
            break;
        }
    }
    let expired = HOLD.expired.load(Acquire);
    let pass = result.is_ok()
        && latency.within(PUSH_MIN, PUSH_MAX)
        && covered == TRIALS
        && ack_timeouts == 0
        && expired == 0;
    log!(
        "DEADMAN_PRIMASK pass={} trials={TRIALS} covered={covered} ack_timeouts={ack_timeouts} proc0_expired={expired} lat_min={} lat_max={} lo={PUSH_MIN} hi={PUSH_MAX} excess_min={} excess_max={} error={}\n",
        u8::from(pass),
        latency.min,
        latency.max,
        excess(&latency, PUSH_LOW, BOUND1).0,
        excess(&latency, PUSH_LOW, BOUND1).1,
        result.err().unwrap_or("None"),
    )
    .ok();
    result?;
    check(pass, "primask")
}

/// Feeding every half timeout never trips. One period past the deadline it has tripped, the
/// late push is refused by `feed`, and a token pushed anyway does not raise the pin.
pub fn overrun(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    bench.clear_pulses();
    let mut latency = Span::new();
    let (mut refused, mut stale_held) = (0, 0);
    for trial in 0..TRIALS {
        rearm(bench)?;
        feed_for(bench, if trial == 0 { 1_000 } else { 20 }, CONTROL_PERIOD)?;
        let start = cycle();
        bench.dm.feed().map_err(|_| "last feed refused")?;
        latency.add(until_low(start, LATE_PUSH).ok_or("no trip before the late push")?);
        while since(start) < LATE_PUSH {}
        refused += u32::from(bench.dm.feed() == Err(Feed::Tripped));
        bench.push_stale();
        let watch = now_us();
        let mut low = true;
        while now_us().wrapping_sub(watch) < STALE_WATCH_US {
            low &= !net_high();
        }
        stale_held += u32::from(low && bench.latched() && bench.tx_level() == 1);
        one_pulse(bench)?;
    }
    let pass = latency.within(PUSH_MIN, PUSH_MAX) && refused == TRIALS && stale_held == TRIALS;
    log!(
        "DEADMAN_OVERRUN pass={} trials={TRIALS} refused={refused} stale_held={stale_held} lat_min={} lat_max={} lo={PUSH_MIN} hi={PUSH_MAX} excess_min={} excess_max={} late={LATE_PUSH}\n",
        u8::from(pass),
        latency.min,
        latency.max,
        excess(&latency, PUSH_LOW, BOUND1).0,
        excess(&latency, PUSH_LOW, BOUND1).1,
    )
    .ok();
    check(pass, "overrun")
}

/// FORCE on GPIO13, then 1 ms to settle before the observers are armed.
pub fn force(bench: &mut Bench) -> Result {
    bench.wait_latched()?;
    bench.force()?;
    let start = now_us();
    while now_us().wrapping_sub(start) < 1_000 {}
    bench.clear_pulses();
    let pass = bench.pins_forced() && !net_high();
    log!(
        "DEADMAN_FORCE pass={} low={}\n",
        u8::from(pass),
        u8::from(!net_high())
    )
    .ok();
    check(pass, "force")
}

/// 10^4 re-arms under FORCE with 0–8 tokens left in the FIFO: the net never reads high, the
/// sampler records no pulse, and each latch comes within the bound of its level.
pub fn rearm_glitch(bench: &mut Bench) -> Result {
    check(bench.forced && bench.pins_forced(), "not forced")?;
    drain_fifo(bench)?;
    bench.clear_pulses();
    let mut latch = [Span::new(); 9];
    let (mut high_samples, mut pulses, mut audits) = (0u32, 0usize, 0u32);
    let mut result = Ok(());
    for i in 0..REARMS {
        let level = (i % 9) as usize;
        if let Err(error) = bench.wait_latched() {
            result = Err(error);
            break;
        }
        for _ in 0..level {
            bench.push_stale();
        }
        if bench.tx_level() != level as u32 {
            result = Err("stale level");
            break;
        }
        let start = cycle();
        if bench.dm.rearm().is_err() {
            result = Err("rearm refused");
            break;
        }
        loop {
            high_samples += u32::from(net_high());
            if bench.latched() {
                latch[level].add(since(start));
                break;
            }
            if since(start) > 4 * BOUND8 {
                result = Err("no latch");
                break;
            }
        }
        if result.is_err() {
            break;
        }
        if i % 1_000 == 999 {
            pulses += bench.take_pulses(&mut []);
            audits += u32::from(bench.pins_forced());
        }
    }
    pulses += bench.take_pulses(&mut []);
    let mut bounds = true;
    for (level, span) in latch.iter().enumerate() {
        let (low, high) = latch_range(level as u32);
        bounds &= span.within(low, high);
        log!(
            "DEADMAN_REARM_LEVEL level={level} count={} latch_min={} latch_max={} lo={low} hi={high} excess_min={} excess_max={}\n",
            span.count,
            span.min,
            span.max,
            excess(span, low + SKEW, high - GATE_LATCH).0,
            excess(span, low + SKEW, high - GATE_LATCH).1,
        )
        .ok();
    }
    let count: u32 = latch.iter().map(|span| span.count).sum();
    let pass = result.is_ok()
        && count == REARMS
        && high_samples == 0
        && pulses == 0
        && audits == REARMS / 1_000
        && bounds;
    log!(
        "DEADMAN_REARM pass={} rearms={count} high_samples={high_samples} pulses={pulses} audits={audits} forced={} error={}\n",
        u8::from(pass),
        u8::from(bench.pins_forced()),
        result.err().unwrap_or("None"),
    )
    .ok();
    result?;
    check(pass, "rearm glitch")
}

/// The interpreter's latch time after the clear, `3N + 5L' + 6` with `L' = max(L, 1)`, as a
/// SysTick range around the HAL's re-arm call.
pub const fn latch_range(level: u32) -> (u32, u32) {
    let words = if level == 0 { 1 } else { level };
    let cycles = 3 * TOKEN + 5 * words + 6;
    (cycles - SKEW, cycles + GATE_LATCH)
}

/// The detector control: isolating GPIO13 for 100 µs under FORCE must read high at GPIO23,
/// once, through its pull-up.
pub fn hiz_control(bench: &mut Bench) -> Result {
    check(bench.forced && bench.pins_forced(), "not forced")?;
    bench.clear_pulses();
    let start = cycle();
    bench.isolate(true);
    let rise = until_high(start, HIZ_US * 200);
    while since(start) < HIZ_US * 200 {}
    bench.isolate(false);
    let fall = until_low(cycle(), 400);
    let mut widths = [0; 4];
    let count = bench.take_pulses(&mut widths);
    let pass = rise.is_some() && fall.is_some() && count == 1 && bench.pins_forced();
    log!(
        "DEADMAN_HIZ pass={} rise_cycles={} fall_cycles={} pulses={count} width={}\n",
        u8::from(pass),
        rise.unwrap_or(u32::MAX),
        fall.unwrap_or(u32::MAX),
        widths[0],
    )
    .ok();
    check(pass, "hiz control")
}

/// The high time after a re-arm with 1 or 8 tokens queued, timed by the sampler:
/// `3N + 5L` cycles (interpreter) within ±4.
pub fn dwell(bench: &mut Bench) -> Result {
    if bench.forced {
        bench.release()?;
    }
    drain_fifo(bench)?;
    // The gate observes GPIO13's own input, the pin SM0 drives. GPIO23 behind the 1 kΩ adds the
    // net's rise/fall asymmetry (HW 2026-12-01) and is only reported (`dwell_paths`).
    bench.set_sampler_pin(13);
    let measuring = bench.sampler_pin();
    bench.clear_pulses();
    let mut result = Ok(());
    let mut widths = [Span::new(); 2];
    let mut pass = measuring == 13;
    for (index, level) in [1u32, 8].into_iter().enumerate() {
        let expected = 3 * TOKEN + 5 * level;
        let width = &mut widths[index];
        let mut levels = 0;
        for _ in 0..TRIALS {
            for _ in 0..level {
                bench.push_stale();
            }
            levels += u32::from(bench.tx_level() == level);
            if let Err(error) = dwell_trial(bench).map(|w| width.add(w)) {
                result = Err(error);
                break;
            }
        }
        let row = width.within(expected - 4, expected + 4) && levels == TRIALS;
        pass &= row;
        log!(
            "DEADMAN_DWELL pass={} pin={measuring} level={level} trials={TRIALS} levels={levels} width_min={} width_max={} expected={expected}\n",
            u8::from(row),
            width.min,
            width.max,
        )
        .ok();
    }
    // Every pairing of an L=8 and an L=1 trial: 5 cycles per word, ±2 for the sampler's even
    // readings.
    let slope = (
        widths[1].min as i32 - widths[0].max as i32,
        widths[1].max as i32 - widths[0].min as i32,
    );
    let slope_ok = widths[0].count > 0
        && widths[1].count > 0
        && (SLOPE - 2..=SLOPE + 2).contains(&slope.0)
        && (SLOPE - 2..=SLOPE + 2).contains(&slope.1);
    pass &= slope_ok;
    log!(
        "DEADMAN_DWELL_SLOPE pass={} min={} max={} lo={} hi={}\n",
        u8::from(slope_ok),
        slope.0,
        slope.1,
        SLOPE - 2,
        SLOPE + 2,
    )
    .ok();
    let reports = result
        .and_then(|()| dwell_levels(bench))
        .and_then(|()| dwell_paths(bench));
    bench.set_sampler_pin(23);
    bench.set_en_drive(false);
    let after = bench.sampler_pin();
    pass &= after == 23;
    log!(
        "DEADMAN_DWELL_JMP pass={} measure={measuring} after={after}\n",
        u8::from(measuring == 13 && after == 23)
    )
    .ok();
    reports?;
    check(pass, "dwell")
}

/// Interpreter: 5 cycles per queued word.
const SLOPE: i32 = 5 * 7;

/// One re-arm with the tokens already queued; the high width on the sampler's pin.
fn dwell_trial(bench: &mut Bench) -> Result<u32> {
    bench.dm.rearm().map_err(|_| "dwell rearm")?;
    bench.wait_latched()?;
    one_pulse(bench)
}

/// Report only, declared before data: GPIO13's own input for L = 1..8. The sampler returns even
/// widths only, so an even expectation (odd L) must read exactly and an odd one ±1.
fn dwell_levels(bench: &mut Bench) -> Result {
    const TRIALS: u32 = 20;
    bench.set_sampler_pin(13);
    for level in 1..=8u32 {
        let mut width = Span::new();
        for _ in 0..TRIALS {
            drain_fifo(bench)?;
            bench.clear_pulses();
            for _ in 0..level {
                bench.push_stale();
            }
            width.add(dwell_trial(bench)?);
        }
        log!(
            "DEADMAN_DWELL_LEVEL pin=13 level={level} trials={TRIALS} width_min={} width_max={} expected={}\n",
            width.min,
            width.max,
            3 * TOKEN + 5 * level,
        )
        .ok();
    }
    Ok(())
}

/// Report only: the same widths through GPIO23 behind the 1 kΩ (the net's edge asymmetry, not
/// the SM's time) and on GPIO13, each at 4 mA slow and 12 mA fast slew.
fn dwell_paths(bench: &mut Bench) -> Result {
    const TRIALS: u32 = 20;
    for (pin, fast) in [(23u8, false), (13, false), (23, true), (13, true)] {
        bench.set_sampler_pin(pin);
        bench.set_en_drive(fast);
        for level in [1u32, 8] {
            let mut width = Span::new();
            for _ in 0..TRIALS {
                drain_fifo(bench)?;
                bench.clear_pulses();
                for _ in 0..level {
                    bench.push_stale();
                }
                width.add(dwell_trial(bench)?);
            }
            log!(
                "DEADMAN_DWELL_PATH pin={pin} drive={} level={level} trials={TRIALS} width_min={} width_max={} expected={}\n",
                if fast { "12mA-fast" } else { "4mA-slow" },
                width.min,
                width.max,
                3 * TOKEN + 5 * level,
            )
            .ok();
        }
    }
    Ok(())
}

pub fn release(bench: &mut Bench) -> Result {
    bench.release()?;
    log!("DEADMAN_RELEASE pass=1\n").ok();
    Ok(())
}
