//! Safety trips from a running PWM output (README.md, "trips").
//!
//! proc0 is the monitor core and runs the rows; proc1 owns the outputs (EN on GPIO13, PWM0
//! channel 0 on GPIO12 at 20 kHz). Both read the loopback pads GPIO22 (PWM) and GPIO23 (EN)
//! through RIO SYNC_IN, stamped with TIMER (µs). Rows, in this order:
//!
//! - `SOBS_TRIP` (20): armed at 50 %, the owner waits for GPIO22 high, trips and samples.
//! - `SOBS_AUDIT` (20): armed at 50 %, proc0 writes GPIO12's CTRL once with its output forced
//!   high (OUTOVER = 3, OEOVER = 3) and samples. Without EN low within the bound and a margin
//!   proc0 writes the original CTRL back itself.
//! - `SOBS_END` (1): armed at 50 %, the owner drops its `Safe` (default) or stops its core
//!   (`end-stop`).
//!
//! Each row prints whether its stimulus happened (`armed`); `verify.py` judges the rows.
use crate::{now, rp1, since};
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{
    log,
    pwm::{Config, DutyTicks},
    safety::{Phase, Reporter, State},
};
use rp1_rt::shared;

/// 20 kHz on the 50 MHz PWM clock (50 µs).
const PERIOD_TICKS: u32 = 2_500;
/// 50 %.
const DUTY: u32 = 1_250;
const TRIP_CODE: u16 = 0x5b;
const REPS: u32 = 20;
/// How long a row samples after its stimulus, beyond the bound (µs).
const OBSERVE_US: u32 = 1_000;
/// W, the FORCE's time for all outputs: this lab's assumption (README.md), `verify.py`'s too.
const W_ALLOW_US: u32 = 5;
/// The pin audit's bound, S + M + W + SLACK (µs, `verify.py`), and the margin after which
/// proc0 restores GPIO12's CTRL itself.
const AUDIT_BOUND_US: u32 = 5_000 + 1_000 + W_ALLOW_US + 50;
const AUDIT_MARGIN_US: u32 = 5_000;
/// GPIO12's CTRL; OUTOVER (bits 13:12) = 3 drives the output high, OEOVER (15:14) = 3 enables it.
const CTRL12: usize = 0x400d_0004 + 8 * 12;
const FORCE_HIGH: u32 = 3 << 12 | 3 << 14;
const RIO_SYNC_IN: usize = 0x400e_0008;

const QUIET: u32 = 0;
const ARM: u32 = 1;
const OP_TRIP: u32 = 1;
const OP_END: u32 = 2;
const RESULT_WORDS: usize = 8;

/// proc0 writes `mode`, `duty`, then `request` (`seq << 8 | op`, release); proc1 runs the request,
/// writes `result` and then `done = seq` (release). For `end-stop`, proc1 writes `result[0]` and
/// `ready = seq` before it stops.
struct Mailbox {
    mode: AtomicU32,
    duty: AtomicU32,
    request: AtomicU32,
    done: AtomicU32,
    #[cfg_attr(not(feature = "end-stop"), allow(dead_code))]
    ready: AtomicU32,
    result: [AtomicU32; RESULT_WORDS],
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
static MAILBOX: Mailbox = Mailbox {
    mode: AtomicU32::new(QUIET),
    duty: AtomicU32::new(0),
    request: AtomicU32::new(0),
    done: AtomicU32::new(0),
    ready: AtomicU32::new(0),
    result: [const { AtomicU32::new(0) }; RESULT_WORDS],
};

fn reg(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// (PWM at GPIO22, EN at GPIO23).
fn pads() -> (bool, bool) {
    let pads = reg(RIO_SYNC_IN);
    (pads & 1 << 22 != 0, pads & 1 << 23 != 0)
}

/// Samples from `from` until `until` µs after it: the first sample with EN low at or after
/// `from`, the samples with PWM high before it and those with EN or PWM high from W_ALLOW_US
/// after it on.
#[derive(Default)]
struct Watch {
    en_low_at: Option<u32>,
    en_high_after: u32,
    pwm_high_after: u32,
    /// Samples with GPIO22 high before EN fell.
    pwm_high_before: u32,
    samples: u32,
    max_gap_us: u32,
}
impl Watch {
    fn run(from: u32, until: u32, mut stop: impl FnMut(&Self) -> bool) -> Self {
        let mut watch = Self::default();
        let mut last = now();
        while since(from) < until && !stop(&watch) {
            let at = now();
            let (pwm, en) = pads();
            watch.samples += 1;
            watch.max_gap_us = watch.max_gap_us.max(at.wrapping_sub(last));
            last = at;
            match watch.en_low_at {
                None if !en => watch.en_low_at = Some(at),
                None => watch.pwm_high_before += u32::from(pwm),
                // The FORCE stores the outputs one after the other, within W.
                Some(low) if at.wrapping_sub(low) >= W_ALLOW_US => {
                    watch.en_high_after += u32::from(en);
                    watch.pwm_high_after += u32::from(pwm);
                }
                Some(_) => {}
            }
        }
        watch
    }
    fn words(&self, from: u32) -> [u32; 5] {
        [
            u32::from(self.en_low_at.is_some()),
            self.en_low_at.map_or(0, |at| at.wrapping_sub(from)),
            self.en_high_after,
            self.pwm_high_after,
            self.samples << 16 | self.max_gap_us.min(0xffff),
        ]
    }
}

// ---- proc1: the owner ------------------------------------------------------------------------

pub fn owner(p: rp1::Proc1Resources, clocks: &rp1_hal::clocks::Clocks) -> ! {
    let pwm = p.pwm0.init(clocks).unwrap();
    let mut safe = Some(
        p.safety
            .gpio12(pwm.channel0, Config::from_ticks(PERIOD_TICKS))
            .unwrap(),
    );
    let mut served = 0;
    loop {
        if let Some(safe) = safe.as_mut() {
            let phase = safe.service();
            if MAILBOX.mode.load(Relaxed) == ARM {
                if phase == Phase::Offered {
                    safe.arm_local();
                }
                let duty = MAILBOX.duty.load(Relaxed);
                let _ = safe.drive_local(|| DutyTicks::new(duty));
            }
        }
        let request = MAILBOX.request.load(Acquire);
        let seq = request >> 8;
        if seq == served {
            continue;
        }
        served = seq;
        let mut result = [0u32; RESULT_WORDS];
        match request & 0xff {
            OP_TRIP => {
                let Some(owned) = safe.as_ref() else {
                    publish(seq, &result);
                    continue;
                };
                // Trip inside a high phase of the PWM (200 µs at most: four periods).
                let start = now();
                while !pads().0 && since(start) < 200 {}
                let in_high = pads().0;
                let at = now();
                owned.trip(TRIP_CODE);
                let watch = Watch::run(at, OBSERVE_US, |_| false);
                result[..5].copy_from_slice(&watch.words(at));
                result[5] = u32::from(in_high);
                result[6] = at;
            }
            OP_END => {
                let at = now();
                #[cfg(feature = "end-stop")]
                {
                    MAILBOX.result[0].store(at, Relaxed);
                    MAILBOX.ready.store(seq, Release);
                    rp1_rt::status::stop(u32::from(TRIP_CODE));
                }
                #[cfg(not(feature = "end-stop"))]
                {
                    drop(safe.take());
                    let watch = Watch::run(at, OBSERVE_US, |_| false);
                    result[..5].copy_from_slice(&watch.words(at));
                    result[6] = at;
                }
            }
            _ => {}
        }
        publish(seq, &result);
    }
}

fn publish(seq: u32, result: &[u32; RESULT_WORDS]) {
    for (slot, value) in MAILBOX.result.iter().zip(result) {
        slot.store(*value, Relaxed);
    }
    MAILBOX.done.store(seq, Release);
}

// ---- proc0: the monitor core, which runs the rows ---------------------------------------------

struct Rows {
    reporter: Reporter,
    seq: u32,
}

/// After proc0 made GPIO22 and GPIO23 inputs and launched proc1.
pub fn monitor_core(reporter: Reporter) -> ! {
    let mut rows = Rows { reporter, seq: 0 };
    log!(
        "SOBS_TRIPS_START period_ticks={PERIOD_TICKS} duty={DUTY} code={TRIP_CODE} reps={REPS} end={}\n",
        if cfg!(feature = "end-stop") { "stop" } else { "drop" }
    )
    .unwrap();
    for rep in 0..REPS {
        rows.trip(rep);
    }
    for rep in 0..REPS {
        rows.audit(rep);
    }
    rows.end();
    // Whatever happened: the pads for 10 ms.
    let (mut pwm_high, mut en_high, mut samples) = (0, 0, 0);
    let start = now();
    while since(start) < 10_000 {
        let (pwm, en) = pads();
        pwm_high += u32::from(pwm);
        en_high += u32::from(en);
        samples += 1;
    }
    log!(
        "SOBS_TRIPS_END samples={samples} gpio22_high={pwm_high} gpio23_high={en_high} ctrl12=0x{:08x}\n",
        reg(CTRL12)
    )
    .unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

impl Rows {
    /// Ask the owner to arm at 50 % and wait for Armed (3 s). Then 1 ms of samples: the arm
    /// and the counts `[samples, en_high, pwm_high]`.
    fn arm(&self) -> Option<(u32, [u32; 3])> {
        MAILBOX.duty.store(DUTY, Relaxed);
        MAILBOX.mode.store(ARM, Release);
        let start = now();
        let arm = loop {
            let state = self.reporter.state();
            if state.state == State::Armed {
                break state.arm;
            }
            if since(start) > 3_000_000 {
                MAILBOX.mode.store(QUIET, Release);
                return None;
            }
        };
        // Two periods of the new duty, then the samples.
        let settle = now();
        while since(settle) < 2_000 {}
        let mut counts = [0u32; 3];
        let at = now();
        while since(at) < 1_000 {
            let (pwm, en) = pads();
            counts[0] += 1;
            counts[1] += u32::from(en);
            counts[2] += u32::from(pwm);
        }
        Some((arm, counts))
    }

    fn request(&mut self, op: u32) -> Option<[u32; RESULT_WORDS]> {
        self.seq += 1;
        MAILBOX.request.store(self.seq << 8 | op, Release);
        let start = now();
        while MAILBOX.done.load(Acquire) != self.seq {
            if since(start) > 2_000_000 {
                return None;
            }
        }
        Some(core::array::from_fn(|i| MAILBOX.result[i].load(Relaxed)))
    }

    /// Back to quiet; wait (100 ms at most) for the monitor to block `arm`, and print its record.
    fn record(&self, arm: u32) {
        MAILBOX.mode.store(QUIET, Release);
        let start = now();
        while since(start) < 100_000 {
            let state = self.reporter.state();
            if state.state == State::Blocked && state.arm == arm {
                break;
            }
        }
        let state = self.reporter.state();
        let blocked = u8::from(state.state == State::Blocked && state.arm == arm);
        match self.reporter.last_trip() {
            Some(trip) => {
                log!(" blocked={blocked} trip_arm={} reason=", trip.arm).unwrap();
                match trip.reason {
                    Some(reason) => log!("{reason:?}").unwrap(),
                    None => log!("none").unwrap(),
                }
                match trip.code {
                    Some(code) => log!(" code_core={} code={}", code.core, code.code).unwrap(),
                    None => log!(" code_core=none code=none").unwrap(),
                }
                match trip.pin {
                    Some(pin) => log!(" pin={} register={:?}\n", pin.gpio, pin.register).unwrap(),
                    None => log!(" pin=none register=none\n").unwrap(),
                }
            }
            None => log!(" blocked={blocked} trip_arm=none reason=none code_core=none code=none pin=none register=none\n").unwrap(),
        }
    }

    fn trip(&mut self, rep: u32) {
        let Some((arm, counts)) = self.arm() else {
            log!("SOBS_TRIP rep={rep} armed=0\n").unwrap();
            return;
        };
        let result = self.request(OP_TRIP);
        let r = result.unwrap_or([0; RESULT_WORDS]);
        log!(
            "SOBS_TRIP rep={rep} armed=1 arm={arm} armed_samples={} armed_en_high={} armed_pwm_high={} done={} in_high={} en_low={} en_low_us={} en_high_after={} pwm_high_after={} samples={} max_gap_us={}",
            counts[0], counts[1], counts[2], u8::from(result.is_some()), r[5], r[0], r[1], r[2], r[3], r[4] >> 16, r[4] & 0xffff
        )
        .unwrap();
        self.record(arm);
    }

    fn audit(&mut self, rep: u32) {
        let Some((arm, counts)) = self.arm() else {
            log!("SOBS_AUDIT rep={rep} armed=0\n").unwrap();
            return;
        };
        let original = reg(CTRL12);
        let at = now();
        write(CTRL12, original | FORCE_HIGH);
        let watch = Watch::run(at, AUDIT_BOUND_US + AUDIT_MARGIN_US, |watch| {
            watch.en_low_at.is_some()
        });
        // Bounded: without a trip the row writes the original CTRL back itself.
        let restored = watch.en_low_at.is_none();
        if restored {
            write(CTRL12, original);
        }
        let ctrl_after = reg(CTRL12);
        let after = Watch::run(now(), OBSERVE_US, |_| false);
        let w = watch.words(at);
        log!(
            "SOBS_AUDIT rep={rep} armed=1 arm={arm} armed_samples={} armed_en_high={} armed_pwm_high={} original=0x{original:08x} written=0x{:08x} ctrl_after=0x{ctrl_after:08x} restored={} en_low={} en_low_us={} pwm_high_before={} samples_before={} en_high_after={} pwm_high_after={} samples={} max_gap_us={}",
            counts[0], counts[1], counts[2], original | FORCE_HIGH, u8::from(restored), w[0], w[1],
            watch.pwm_high_before, watch.samples, after.en_high_after, after.pwm_high_after,
            after.samples, watch.max_gap_us.max(after.max_gap_us)
        )
        .unwrap();
        self.record(arm);
    }

    #[cfg(not(feature = "end-stop"))]
    fn end(&mut self) {
        let Some((arm, counts)) = self.arm() else {
            log!("SOBS_END kind=drop armed=0\n").unwrap();
            return;
        };
        let result = self.request(OP_END);
        let r = result.unwrap_or([0; RESULT_WORDS]);
        log!(
            "SOBS_END kind=drop armed=1 arm={arm} armed_samples={} armed_en_high={} armed_pwm_high={} done={} en_low={} en_low_us={} en_high_after={} pwm_high_after={} samples={} max_gap_us={}",
            counts[0], counts[1], counts[2], u8::from(result.is_some()), r[0], r[1], r[2], r[3], r[4] >> 16, r[4] & 0xffff
        )
        .unwrap();
        self.record(arm);
    }

    #[cfg(feature = "end-stop")]
    fn end(&mut self) {
        let Some((arm, counts)) = self.arm() else {
            log!("SOBS_END kind=stop armed=0\n").unwrap();
            return;
        };
        self.seq += 1;
        let seq = self.seq;
        // proc0 samples from before the request: the owner cannot sample after its stop.
        let from = now();
        MAILBOX.request.store(seq << 8 | OP_END, Release);
        let watch = Watch::run(from, 2_000_000, |watch| {
            watch.en_low_at.is_some_and(|low| since(low) > OBSERVE_US)
        });
        let ready = MAILBOX.ready.load(Acquire) == seq;
        let at = MAILBOX.result[0].load(Relaxed);
        let terminal = rp1_rt::status::terminal(1);
        let latency = watch.en_low_at.map_or(0, |low| low.wrapping_sub(at) as i32);
        log!(
            "SOBS_END kind=stop armed=1 arm={arm} armed_samples={} armed_en_high={} armed_pwm_high={} done={} en_low={} en_low_us={latency} en_high_after={} pwm_high_after={} samples={} max_gap_us={} state={:?} stop_reason={}",
            counts[0], counts[1], counts[2], u8::from(ready), u8::from(watch.en_low_at.is_some()),
            watch.en_high_after, watch.pwm_high_after, watch.samples, watch.max_gap_us,
            terminal.map(|t| t.state), terminal.map_or(0, |t| t.reason)
        )
        .unwrap();
        self.record(arm);
    }
}
