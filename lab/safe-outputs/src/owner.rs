//! proc1: the owner of the safety outputs. Its loop samples the loopback pads, services the
//! gate, asks for offers and drives as proc0's mailbox says, and runs proc0's numbered
//! requests to the end before publishing their results.
use crate::{probe, rp1, shared::*};
use core::sync::atomic::Ordering::{Relaxed, Release};
use rp1_hal::{
    pwm::{Config, DutyTicks},
    safety::{Phase, PwmOutput, Safe},
};

/// The code of the owner's trips.
pub const TRIP_CODE: u16 = 0x5a;
/// 10 kHz on the 50 MHz PWM clock: 5,000 ticks (100 µs), settles in 200 µs.
pub const PERIOD_TICKS: u32 = 5_000;
pub type Motor = PwmOutput<0, 0>;
/// EN (GPIO13): its CTRL and RUN word (RIO), for the overwrite of `OP_UNACKED`.
const EN_CTRL: usize = 0x400d_0004 + 8 * 13;
const EN_RUN: u32 = 5;
const WATCH_US: u32 = 50_000;

pub fn run(clocks: &rp1_hal::clocks::Clocks, p: rp1::Proc1Resources) -> ! {
    let pwm = p.pwm0.init(clocks).unwrap();
    let mut safe = p
        .safety
        .gpio12(pwm.channel0, Config::from_ticks(PERIOD_TICKS))
        .unwrap();
    let mut served = MAILBOX.request.load(Relaxed) >> 8;
    let mut gaps = [Gaps::default(), Gaps::default()];
    loop {
        step(&mut safe);
        if let Some((seq, op)) = next_request(&mut served) {
            one_shot(&mut safe, &mut gaps, seq, op);
        }
    }
}

/// One turn of the owner's loop: sample, service, ask and drive as `mode` says.
fn step(safe: &mut Safe<Motor>) -> Phase {
    MAILBOX.observer.sample();
    let phase = safe.service();
    let mode = MAILBOX.mode.load(Relaxed);
    if mode != QUIET && phase == Phase::Offered {
        safe.arm_local();
    }
    if mode == ARM_DRIVE {
        let duty = MAILBOX.duty.load(Relaxed);
        let _ = safe.drive_local(|| DutyTicks::new(duty));
    }
    phase
}

fn trip(safe: &Safe<Motor>) -> u32 {
    let at = now_us();
    safe.trip(TRIP_CODE);
    at
}

fn one_shot(safe: &mut Safe<Motor>, gaps: &mut [Gaps; 2], seq: u32, op: u32) {
    let arg = MAILBOX.arg.load(Relaxed);
    match op {
        OP_TRIP => publish(seq, &[trip(safe)]),
        OP_STALL => {
            let (began, ended) = stall(arg);
            publish(seq, &[began, ended]);
        }
        OP_FORCE_CYCLES => {
            let (sram, isram) = (
                force_cycles(force_in_shared_sram),
                force_cycles(force_in_isram),
            );
            let stamps = probe::stamp_pair_cost();
            let result = [
                sram.0, sram.1, sram.2, isram.0, isram.1, isram.2, stamps.0, stamps.1,
            ];
            publish(seq, &result);
        }
        OP_PRESENT => publish(seq, &present(safe)),
        OP_CAPTURE_NEXT => {
            let old_duty = &mut gaps[CAPTURE_OLD_DUTY as usize];
            publish(seq, &capture_next(safe, old_duty));
        }
        OP_ARM_TRIP => {
            let collide = &mut gaps[CAPTURE_COLLIDE as usize];
            publish(seq, &arm_then_trip(safe, collide, arg));
        }
        OP_ARM_CONTENDED => publish(seq, &arm_then_trip(safe, &mut Gaps::default(), arg)),
        OP_UNACKED => publish(seq, &unacked(safe, seq)),
        OP_LOOP_CYCLES => publish(seq, &loop_cycles(safe)),
        OP_GAPS => publish(seq, &gaps[arg as usize & 1].words()),
        OP_PANIC => end_with_panic(),
        OP_FAULT => end_with_fault(),
        OP_WATCH_MONITOR_END => monitor_ended(safe, seq),
        _ => {}
    }
}

/// proc1's samples for `us` µs, serving as usual.
fn watch(safe: &mut Safe<Motor>, us: u32) {
    let start = now_us();
    while since(start) < us {
        step(safe);
    }
}

fn present(safe: &mut Safe<Motor>) -> [u32; 4] {
    let o = &MAILBOX.observer;
    o.clear_counts();
    let mut en_high = 0;
    let start = now_us();
    while since(start) < WATCH_US {
        step(safe);
        en_high += o.en_high.load(Relaxed);
    }
    [
        o.samples.load(Relaxed),
        en_high,
        o.out_with_en.load(Relaxed),
        o.max_gap_us.load(Relaxed),
    ]
}

/// The next release, captured by this core from before it asks: EN's rise and the PWM pad
/// while EN is high, with the longest gap between samples (which decides what the capture can
/// show).
fn capture_next(safe: &mut Safe<Motor>, gaps: &mut Gaps) -> [u32; 6] {
    let o = &MAILBOX.observer;
    let rises = o.rose.load(Relaxed);
    o.clear_counts();
    let (mut arm, mut rose, mut samples, mut with_en) = (0, false, 0, 0);
    let mut last = None;
    let mut sample = |gaps: &mut Gaps| {
        o.sample();
        let at = o.last.load(Relaxed);
        if let Some(before) = last.replace(at) {
            gaps.add(at.wrapping_sub(before));
        }
    };
    let start = now_us();
    while since(start) < 3_000_000 {
        sample(gaps);
        if !rose && o.rose.load(Relaxed) != rises {
            rose = true;
            o.clear_counts();
            sample(gaps);
        }
        if rose && since(o.rose.load(Relaxed)) >= WATCH_US {
            samples = o.samples.load(Relaxed);
            with_en = o.out_with_en.load(Relaxed);
            break;
        }
        if safe.service() == Phase::Offered && arm == 0 {
            arm = safe.state().arm;
            safe.arm_local();
        }
    }
    let gap = o.max_gap_us.load(Relaxed);
    [
        arm,
        u32::from(rose),
        samples,
        with_en,
        gap,
        o.rose.load(Relaxed),
    ]
}

/// EN as this core samples it: from its first sample on, the longest gap between two samples
/// and the last sample that saw EN high.
struct EnCapture {
    from: u32,
    last: u32,
    samples: u32,
    max_gap_us: u32,
    high_samples: u32,
    last_high_at: u32,
    gaps: Gaps,
}
impl EnCapture {
    fn new() -> Self {
        Self {
            from: 0,
            last: 0,
            samples: 0,
            max_gap_us: 0,
            high_samples: 0,
            last_high_at: 0,
            gaps: Gaps::default(),
        }
    }
    fn sample(&mut self) {
        let o = &MAILBOX.observer;
        o.sample();
        let at = o.last.load(Relaxed);
        if self.samples == 0 {
            self.from = at;
        } else {
            let gap = at.wrapping_sub(self.last);
            self.max_gap_us = self.max_gap_us.max(gap);
            self.gaps.add(gap);
        }
        self.last = at;
        self.samples += 1;
        if o.en_high.load(Relaxed) != 0 {
            self.high_samples += 1;
            self.last_high_at = at;
        }
    }
}

/// One turn of a collision's capture: a sample of EN, then the gate's service.
#[inline(always)]
fn capture_turn(safe: &mut Safe<Motor>, en: &mut EnCapture) -> Phase {
    en.sample();
    safe.service()
}

/// `OP_LOOP_CYCLES`: a turn of the capture after a trip (the watch loop) without interrupts,
/// the part of a gap that is this loop's own.
fn loop_cycles(safe: &mut Safe<Motor>) -> [u32; 3] {
    let mut en = EnCapture::new();
    let (mut n, mut min, mut max) = (0, u32::MAX, 0);
    let start = now_us();
    for _ in 0..1_000 {
        // The watch loop's own check: the last sample's stamp against a time.
        let mut turn = || {
            if (en.last.wrapping_sub(start) as i32) < COLLIDE_WATCH_US as i32 {
                capture_turn(safe, &mut en);
            }
        };
        // Opaque to the compiler: the turn stays where the capture runs it, out of ISRAM.
        let cycles = time_turn(core::hint::black_box(&mut turn));
        n += 1;
        min = min.min(cycles);
        max = max.max(cycles);
    }
    [n, min, max]
}

/// One timed turn. The stamps run from ISRAM wherever the turn's code is.
#[rp1_rt::isram]
fn time_turn(turn: &mut dyn FnMut()) -> u32 {
    rp1_rt::interrupt::__primask_free(|| {
        let began = probe::stamp();
        turn();
        probe::elapsed(began, probe::stamp())
    })
}

/// `OP_ARM_TRIP`: ask, trip `delay_us` after asking, keep sampling for `COLLIDE_WATCH_US`.
fn arm_then_trip(safe: &mut Safe<Motor>, gaps: &mut Gaps, delay_us: u32) -> [u32; RESULT_WORDS] {
    let releases = &probe::STATS.releases;
    let windows = releases.windows.load(Relaxed);
    let mut en = EnCapture::new();
    let start = now_us();
    let mut asked = None;
    let mut tripped = None;
    while since(start) < 3_000_000 {
        let phase = capture_turn(safe, &mut en);
        match asked {
            None if phase == Phase::Offered => {
                let arm = safe.state().arm;
                safe.arm_local();
                asked = Some((arm, now_us()));
            }
            Some((arm, at)) if since(at) >= delay_us => {
                // The sample of this turn: whether EN was high when the trip began.
                let before = en.last;
                tripped = Some((arm, at, before, trip(safe)));
                // Only gaps from the last sample before the trip on can hide a late EN high;
                // the turn that asked is longer than the loop's own.
                en.max_gap_us = 0;
                break;
            }
            _ => {}
        }
    }
    let Some((arm, asked_at, before_trip_at, trip_at)) = tripped else {
        return NO_RESULT;
    };
    // Until a sample is stamped COLLIDE_WATCH_US after the trip: the turn's sample comes before
    // its service, so a loop on the time after the turn ends a few µs short.
    while (en.last.wrapping_sub(trip_at) as i32) < COLLIDE_WATCH_US as i32 {
        capture_turn(safe, &mut en);
    }
    gaps.merge(&en.gaps);
    // The window, if one ran: no offer, so no other release, comes within the watch.
    let ran = releases.windows.load(Relaxed) != windows;
    let (entry, end) = if ran {
        (
            releases.entry_us.load(Relaxed),
            releases.end_us.load(Relaxed),
        )
    } else {
        (0, 0)
    };
    [
        arm,
        asked_at,
        trip_at,
        before_trip_at,
        en.from,
        en.last,
        en.samples,
        en.max_gap_us,
        en.high_samples,
        en.last_high_at,
        u32::from(ran),
        entry,
        end,
    ]
}

fn unacked(safe: &mut Safe<Motor>, seq: u32) -> [u32; 3] {
    MAILBOX.stimulus_at.store(0, Relaxed);
    MAILBOX.ready.store(seq, Release);
    while MAILBOX.stimulus_at.load(Relaxed) == 0 {
        step(safe);
    }
    trip(safe);
    // A release whose RUN word landed after the trip's FORCE, with the monitor stopped.
    let over = now_us();
    unsafe { (EN_CTRL as *mut u32).write_volatile(EN_RUN) };
    let o = &MAILBOX.observer;
    let falls = o.fell.load(Relaxed);
    while since(over) < 100_000 && o.fell.load(Relaxed) == falls {
        o.sample();
    }
    [over, o.fell.load(Relaxed), o.en_high.load(Relaxed)]
}

/// (count, min, max) cycles of 1,000 FORCEs, each under PRIMASK between two stamps of this
/// core's SysTick (the backstop's, running; `probe::elapsed`), stamps included.
fn force_cycles(force: fn()) -> (u32, u32, u32) {
    let (mut n, mut min, mut max) = (0, u32::MAX, 0);
    for _ in 0..1_000 {
        let cycles = time_force(force);
        n += 1;
        min = min.min(cycles);
        max = max.max(cycles);
    }
    (n, min, max)
}

/// One timed FORCE. The stamps run from ISRAM wherever the FORCE's code is.
#[rp1_rt::isram]
fn time_force(force: fn()) -> u32 {
    rp1_rt::interrupt::__primask_free(|| {
        let began = probe::stamp();
        force();
        probe::elapsed(began, probe::stamp())
    })
}

#[inline(never)]
fn force_in_shared_sram() {
    unsafe { probe::force(&rp1::safety::TABLE) };
}
#[rp1_rt::isram]
fn force_in_isram() {
    unsafe { probe::force(&rp1::safety::TABLE) };
}

/// proc0 ends (panic or fault) after `ready`: watch EN fall, then log from this core.
fn monitor_ended(safe: &mut Safe<Motor>, seq: u32) -> ! {
    MAILBOX.stimulus_at.store(0, Relaxed);
    MAILBOX.ready.store(seq, Release);
    while MAILBOX.stimulus_at.load(Relaxed) == 0 {
        step(safe);
    }
    let began = MAILBOX.stimulus_at.load(Relaxed);
    watch(safe, 200_000);
    let fell = MAILBOX.observer.fell.load(Relaxed);
    let state = rp1_rt::status::terminal(0).map_or(0, |t| t.state.word());
    rp1_hal::log!(
        "SAFE_END_RESULT kind={} req={seq} ended_core={} core_state={state} began={began} fell={fell} en_high_now={} state={}\n",
        if cfg!(feature = "end-monitor-panic") {
            "monitor_panic"
        } else {
            "monitor_fault"
        },
        0,
        MAILBOX.observer.en_high.load(Relaxed),
        safe.state().state as u32
    )
    .ok();
    loop {
        MAILBOX.observer.sample();
    }
}

pub fn end_with_panic() -> ! {
    MAILBOX.stimulus_at.store(now_us(), Relaxed);
    panic!("safe-outputs: terminal stimulus");
}

pub fn end_with_fault() -> ! {
    MAILBOX.stimulus_at.store(now_us(), Relaxed);
    undefined_instruction()
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
extern "C" fn safe_outputs_udf() -> ! {
    core::arch::naked_asm!("udf #0");
}
fn undefined_instruction() -> ! {
    safe_outputs_udf()
}
