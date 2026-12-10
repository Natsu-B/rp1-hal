//! Safety trips from a running PWM output (README.md, "trips").
//!
//! proc0 is the monitor core and runs the rows; proc1 owns the outputs (EN on GPIO13, PWM0
//! channel 0 on GPIO12 at 20 kHz). proc0 observes the loopback pads GPIO22 (PWM) and GPIO23
//! (EN) through RIO SYNC_IN, stamped with TIMER (µs), from before each stimulus to the end of
//! its window. Rows, in this order:
//!
//! - `SOBS_TRIP` (20): armed at 50 %, the owner waits for a GPIO22 rising edge and calls
//!   `trip(0x5b)`.
//! - `SOBS_AUDIT` (20): armed at 50 %, proc0 writes GPIO12's CTRL once with its output forced
//!   high (OUTOVER = 3, OEOVER = 3).
//! - `SOBS_END` (1): armed at 50 %, the owner drops its `Safe` (default) or stops its core
//!   (`end-stop`).
//!
//! Every row ends with `SOBS_CLEANUP`: proc0 records the monitor's trip, then reports a trip
//! of its own (`Reporter::trip`, a FORCE of every declared pin) whatever happened, and checks
//! both pins' CTRL and PAD words and levels. A row whose cleanup is not confirmed, or whose
//! owner did not answer, ends the campaign (`SOBS_ABORT`). `verify.py` judges the rows.
use crate::{now, rp1, since};
use core::cell::Cell;
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{
    log,
    pwm::{Config, DutyTicks},
    safety::{Phase, Reporter, State, Trip},
};
use rp1_rt::shared;

/// 20 kHz on the 50 MHz PWM clock (50 µs).
const PERIOD_TICKS: u32 = 2_500;
/// 50 %: 25 µs high.
const DUTY: u32 = 1_250;
const TRIP_CODE: u16 = 0x5b;
/// proc0's cleanup trip.
const CLEANUP_CODE: u16 = 0xc1;
const REPS: u32 = 20;
/// How long a row samples after EN fell.
const OBSERVE_US: u32 = 1_000;
/// W, the FORCE's time for all outputs: this lab's assumption (README.md), `verify.py`'s too.
const W_ALLOW_US: u32 = 5;
/// The audit row's criterion, S + M + W + SLACK (µs, `verify.py`). Without EN low by then (and
/// one more sampling turn) proc0 ends the stimulus with its cleanup trip.
const AUDIT_BOUND_US: u32 = 5_000 + 1_000 + W_ALLOW_US + 50;
const AUDIT_CUTOFF_US: u32 = AUDIT_BOUND_US + 100;
/// The longest a trip, drop or stop row waits for EN to fall from its request.
const OWNER_CUTOFF_US: u32 = 5_000;
/// The owner's wait for a GPIO22 rising edge (four periods).
const RISE_WAIT_US: u32 = 200;
const NO_RISE: u32 = u32::MAX;
/// GPIO12's and GPIO13's CTRL and PAD.
const CTRL12: usize = 0x400d_0004 + 8 * 12;
const CTRL13: usize = 0x400d_0004 + 8 * 13;
const PAD12: usize = 0x400f_0004 + 4 * 12;
const PAD13: usize = 0x400f_0004 + 4 * 13;
/// OUTOVER (bits 13:12) = 3 drives the output high, OEOVER (15:14) = 3 enables it.
const FORCE_HIGH: u32 = 3 << 12 | 3 << 14;
/// The gate's safe-low CTRL: the function, OUTOVER = 2 (low), OEOVER = 3.
const SAFE_LOW: u32 = 2 << 12 | 3 << 14;
const FUNCSEL: u32 = 0x1f;
const PAD_OD: u32 = 1 << 7;
/// RIO0 SYNC_IN: the pads' levels after two clk_sys synchronizer stages.
const RIO_SYNC_IN: usize = 0x400e_000c;
/// This core's SysTick current value: it counts down and reloads at each tick.
const SYST_CVR: usize = 0xe000_e018;

const QUIET: u32 = 0;
const ARM: u32 = 1;
const OP_TRIP: u32 = 1;
const OP_END: u32 = 2;

/// proc0 writes `mode`, `duty`, `arm`, then `request` (`seq << 8 | op`, release). proc1 checks
/// the arm, writes `at` and `issued = seq` (release) just before the stimulus, then (unless it
/// stopped) `result` and `done = seq` (release).
struct Mailbox {
    mode: AtomicU32,
    duty: AtomicU32,
    arm: AtomicU32,
    request: AtomicU32,
    issued: AtomicU32,
    at: AtomicU32,
    done: AtomicU32,
    /// `[armed before the call, rise to call µs, SysTick of proc1 during the call]`.
    result: [AtomicU32; 3],
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
static MAILBOX: Mailbox = Mailbox {
    mode: AtomicU32::new(QUIET),
    duty: AtomicU32::new(0),
    arm: AtomicU32::new(0),
    request: AtomicU32::new(0),
    issued: AtomicU32::new(0),
    at: AtomicU32::new(0),
    done: AtomicU32::new(0),
    result: [const { AtomicU32::new(0) }; 3],
};

fn reg(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}
fn systick() -> u32 {
    reg(SYST_CVR)
}

/// (PWM at GPIO22, EN at GPIO23).
fn pads() -> (bool, bool) {
    let pads = reg(RIO_SYNC_IN);
    (pads & 1 << 22 != 0, pads & 1 << 23 != 0)
}

/// Signed µs from `origin` to `at`.
fn rel(at: u32, origin: u32) -> i32 {
    at.wrapping_sub(origin) as i32
}

/// proc0's samples of one row, from before its stimulus to the end of its window. EN's fall is
/// the first EN-low sample after an EN-high one; the samples from W_ALLOW_US after it count
/// highs. SysTick reloads of this core (the monitor's ticks) are kept with the samples around
/// them.
struct Watch {
    start: u32,
    end: u32,
    samples: u32,
    /// EN-low samples before any EN-high one.
    unwitnessed: u32,
    seen_high: bool,
    last_en_high: u32,
    /// (the last EN-high sample, the first EN-low one after it).
    fall: Option<(u32, u32)>,
    en_high_after: u32,
    pwm_high_after: u32,
    max_gap_after: u32,
    /// The longest gap between samples until EN fell.
    max_gap_before: u32,
    /// The last PWM-low sample while EN was still high.
    pwm_low_before_fall: Option<u32>,
    pwm_last_high: Option<u32>,
    /// The first sample of the PWM-low run that lasts to the end.
    pwm_low_since: Option<u32>,
    ticks: [(u32, u32); 4],
    tick_count: u32,
}
impl Watch {
    /// Sample until `stop`; `kick` runs once, after the first sample.
    fn run(mut stop: impl FnMut(&Self, u32) -> bool, kick: impl FnOnce()) -> Self {
        let start = now();
        let mut watch = Self {
            start,
            end: start,
            samples: 0,
            unwitnessed: 0,
            seen_high: false,
            last_en_high: start,
            fall: None,
            en_high_after: 0,
            pwm_high_after: 0,
            max_gap_after: 0,
            max_gap_before: 0,
            pwm_low_before_fall: None,
            pwm_last_high: None,
            pwm_low_since: None,
            ticks: [(0, 0); 4],
            tick_count: 0,
        };
        let mut kick = Some(kick);
        let (mut last, mut cvr) = (start, systick());
        loop {
            let at = now();
            let (pwm, en) = pads();
            let c = systick();
            if c > cvr {
                if let Some(slot) = watch.ticks.get_mut(watch.tick_count as usize) {
                    *slot = (last, at);
                }
                watch.tick_count += 1;
            }
            cvr = c;
            watch.samples += 1;
            if watch.fall.is_none() {
                watch.max_gap_before = watch.max_gap_before.max(at.wrapping_sub(last));
            }
            match watch.fall {
                None if en => {
                    watch.seen_high = true;
                    watch.last_en_high = at;
                    if !pwm {
                        watch.pwm_low_before_fall = Some(at);
                    }
                }
                None if watch.seen_high => watch.fall = Some((watch.last_en_high, at)),
                None => watch.unwitnessed += 1,
                Some((_, low)) => {
                    watch.max_gap_after = watch.max_gap_after.max(at.wrapping_sub(last));
                    if at.wrapping_sub(low) >= W_ALLOW_US {
                        watch.en_high_after += u32::from(en);
                        watch.pwm_high_after += u32::from(pwm);
                    }
                }
            }
            if pwm {
                watch.pwm_last_high = Some(at);
                watch.pwm_low_since = None;
            } else if watch.pwm_low_since.is_none() {
                watch.pwm_low_since = Some(at);
            }
            last = at;
            if let Some(kick) = kick.take() {
                kick();
            }
            if stop(&watch, at) {
                watch.end = at;
                return watch;
            }
        }
    }

    /// EN fell and was observed for OBSERVE_US after it.
    fn observed(&self, at: u32) -> bool {
        self.fall
            .is_some_and(|(_, low)| at.wrapping_sub(low) >= OBSERVE_US)
    }

    /// A monitor tick between the stimulus at `origin` and EN's first low sample.
    fn tick_before_fall(&self, origin: u32) -> bool {
        let Some((_, low)) = self.fall else {
            return false;
        };
        let kept = self.ticks.len().min(self.tick_count as usize);
        self.tick_count as usize > kept
            || self.ticks[..kept]
                .iter()
                .any(|&(before, after)| rel(after, origin) > 0 && rel(before, low) < 0)
    }

    /// The fields common to every row, times from `origin`.
    fn log(&self, origin: u32) {
        let (fell, last_high, low, covered) = match self.fall {
            Some((high, low)) => (
                1,
                rel(high, origin),
                rel(low, origin),
                self.end.wrapping_sub(low),
            ),
            None => (0, rel(self.last_en_high, origin), 0, 0),
        };
        log!(
            " watch_from_us={} watch_to_us={} samples={} gap_before_us={} unwitnessed={} en_fell={fell} en_last_high_us={last_high} en_low_us={low} en_high_after={} pwm_high_after={} gap_after_us={} covered_us={covered} pwm_low={} pwm_low_us={} monitor_tick={}",
            rel(self.start, origin),
            rel(self.end, origin),
            self.samples,
            self.max_gap_before,
            self.unwitnessed,
            self.en_high_after,
            self.pwm_high_after,
            self.max_gap_after,
            u8::from(self.pwm_low_since.is_some()),
            self.pwm_low_since.map_or(0, |t| rel(t, origin)),
            u8::from(self.tick_before_fall(origin)),
        )
        .unwrap();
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
        let arm = MAILBOX.arm.load(Relaxed);
        let armed = safe
            .as_ref()
            .map(|s| s.state())
            .is_some_and(|s| s.state == State::Armed && s.arm == arm);
        let mut result = [u32::from(armed), NO_RISE, 0];
        if armed {
            match request & 0xff {
                OP_TRIP => {
                    // Trip early in a high phase: right after a rising edge seen at GPIO22.
                    let rise = rising_edge();
                    let at = now();
                    issue(seq, at);
                    let before = systick();
                    if let Some(owned) = safe.as_ref() {
                        owned.trip(TRIP_CODE);
                    }
                    result[1] = rise.map_or(NO_RISE, |rise| at.wrapping_sub(rise));
                    result[2] = u32::from(systick() > before);
                }
                OP_END => {
                    let at = now();
                    issue(seq, at);
                    #[cfg(feature = "end-stop")]
                    rp1_rt::status::stop(u32::from(TRIP_CODE));
                    #[cfg(not(feature = "end-stop"))]
                    {
                        let before = systick();
                        drop(safe.take());
                        result[2] = u32::from(systick() > before);
                    }
                }
                _ => {}
            }
        }
        for (slot, value) in MAILBOX.result.iter().zip(result) {
            slot.store(value, Relaxed);
        }
        MAILBOX.done.store(seq, Release);
    }
}

/// The time of the first GPIO22-high sample after a low one, within RISE_WAIT_US.
fn rising_edge() -> Option<u32> {
    let start = now();
    let mut low = false;
    while since(start) < RISE_WAIT_US {
        let at = now();
        let (pwm, _) = pads();
        if pwm && low {
            return Some(at);
        }
        low |= !pwm;
    }
    None
}

fn issue(seq: u32, at: u32) {
    MAILBOX.at.store(at, Relaxed);
    MAILBOX.issued.store(seq, Release);
}

// ---- proc0: the monitor core, which runs the rows ---------------------------------------------

/// The words of the released pins, seen at the first arm.
#[derive(Clone, Copy)]
struct Words {
    ctrl12: u32,
    ctrl13: u32,
    pad12: u32,
    pad13: u32,
}
impl Words {
    fn now() -> Self {
        Self {
            ctrl12: reg(CTRL12),
            ctrl13: reg(CTRL13),
            pad12: reg(PAD12),
            pad13: reg(PAD13),
        }
    }
    fn safe(self) -> Self {
        Self {
            ctrl12: self.ctrl12 & FUNCSEL | SAFE_LOW,
            ctrl13: self.ctrl13 & FUNCSEL | SAFE_LOW,
            ..self
        }
    }
}

struct Rows {
    reporter: Reporter,
    seq: u32,
    last_arm: u32,
    run: Option<Words>,
}

/// What a row's stimulus left for its cleanup.
struct Stimulus {
    arm: u32,
    /// The owner answered (trip and drop: `done`; stop: proc1 Stopped).
    acked: bool,
    /// The cleanup trip must not wait for the monitor's record.
    early: bool,
}

/// After proc0 made GPIO22 and GPIO23 inputs and launched proc1.
pub fn monitor_core(reporter: Reporter) -> ! {
    let mut rows = Rows {
        reporter,
        seq: 0,
        last_arm: 0,
        run: None,
    };
    log!(
        "SOBS_TRIPS_START period_ticks={PERIOD_TICKS} duty={DUTY} code={TRIP_CODE} cleanup_code={CLEANUP_CODE} reps={REPS} end={}\n",
        if cfg!(feature = "end-stop") { "stop" } else { "drop" }
    )
    .unwrap();
    let campaign = (|| {
        for rep in 0..REPS {
            rows.trip(rep)?;
        }
        for rep in 0..REPS {
            rows.audit(rep)?;
        }
        rows.end()
    })();
    if let Err((row, rep, reason)) = campaign {
        log!("SOBS_ABORT row={row} rep={rep} reason={reason}\n").unwrap();
    }
    rows.mode_quiet();
    // The end state: both pins driven low under the gate (CTRL OUTOVER = 2, OEOVER = 3; PAD OD
    // clear), observed for 10 ms.
    let (mut pwm_high, mut en_high, mut samples, mut gap) = (0, 0, 0, 0);
    let start = now();
    let mut last = start;
    while since(start) < 10_000 {
        let at = now();
        let (pwm, en) = pads();
        pwm_high += u32::from(pwm);
        en_high += u32::from(en);
        samples += 1;
        gap = gap.max(at.wrapping_sub(last));
        last = at;
    }
    let end = Words::now();
    let run = rows.run.unwrap_or(Words {
        ctrl12: 0,
        ctrl13: 0,
        pad12: 0,
        pad13: 0,
    });
    log!(
        "SOBS_TRIPS_END samples={samples} max_gap_us={gap} gpio22_high={pwm_high} gpio23_high={en_high} run_known={} run12=0x{:08x} run13=0x{:08x} ctrl12=0x{:08x} ctrl13=0x{:08x} pad_run12=0x{:08x} pad_run13=0x{:08x} pad12=0x{:08x} pad13=0x{:08x} state={:?}\n",
        u8::from(rows.run.is_some()), run.ctrl12, run.ctrl13, end.ctrl12, end.ctrl13, run.pad12,
        run.pad13, end.pad12, end.pad13, rows.reporter.state().state
    )
    .unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

type Abort = (&'static str, u32, &'static str);

impl Rows {
    fn mode_quiet(&self) {
        MAILBOX.mode.store(QUIET, Release);
    }

    /// Ask the owner to arm at 50 % and wait for a fresh arm (3 s). Then 1 ms of samples. Prints
    /// ` armed=…` and returns the arm; `None` if no fresh arm came.
    fn arm(&mut self) -> Option<u32> {
        MAILBOX.duty.store(DUTY, Relaxed);
        MAILBOX.mode.store(ARM, Release);
        let start = now();
        let arm = loop {
            let state = self.reporter.state();
            if state.state == State::Armed && state.arm > self.last_arm {
                break state.arm;
            }
            if since(start) > 3_000_000 {
                log!(" armed=0").unwrap();
                return None;
            }
        };
        self.last_arm = arm;
        // Two periods of the new duty, then 1 ms: EN, PWM occupancy, rising edges, gaps.
        let settle = now();
        while since(settle) < 2_000 {}
        let (mut samples, mut en_high, mut pwm_high, mut rises, mut gap) = (0u32, 0u32, 0, 0, 0);
        let (at, mut last, mut was) = (now(), now(), pads().0);
        while since(at) < 1_000 {
            let t = now();
            let (pwm, en) = pads();
            samples += 1;
            en_high += u32::from(en);
            pwm_high += u32::from(pwm);
            rises += u32::from(pwm && !was);
            gap = gap.max(t.wrapping_sub(last));
            (last, was) = (t, pwm);
        }
        let words = Words::now();
        let run = *self.run.get_or_insert(words);
        log!(
            " armed=1 arm={arm} armed_samples={samples} armed_en_high={en_high} armed_pwm_high={pwm_high} armed_rises={rises} armed_gap_us={gap} run_words={}",
            u8::from(words.ctrl12 == run.ctrl12
                && words.ctrl13 == run.ctrl13
                && words.ctrl12 & !FUNCSEL == 0
                && words.ctrl13 & !FUNCSEL == 0)
        )
        .unwrap();
        Some(arm)
    }

    /// Right before a stimulus: still Armed with `arm`, both pins on their RUN words, EN high.
    fn ready(&self, arm: u32) -> bool {
        let state = self.reporter.state();
        let run = self.run.unwrap();
        state.state == State::Armed
            && state.arm == arm
            && reg(CTRL12) == run.ctrl12
            && reg(CTRL13) == run.ctrl13
            && pads().1
    }

    /// Post `op` and return its sequence number.
    fn post(&mut self, op: u32, arm: u32) -> u32 {
        self.seq += 1;
        MAILBOX.arm.store(arm, Relaxed);
        MAILBOX.request.store(self.seq << 8 | op, Release);
        self.seq
    }

    fn trip(&mut self, rep: u32) -> Result<(), Abort> {
        log!("SOBS_TRIP rep={rep}").unwrap();
        self.owner_row("trip", rep, OP_TRIP)
    }

    #[cfg(not(feature = "end-stop"))]
    fn end(&mut self) -> Result<(), Abort> {
        log!("SOBS_END kind=drop").unwrap();
        self.owner_row("end", 0, OP_END)
    }

    #[cfg(feature = "end-stop")]
    fn end(&mut self) -> Result<(), Abort> {
        log!("SOBS_END kind=stop").unwrap();
        self.owner_row("end", 0, OP_END)
    }

    /// A row whose stimulus is the owner's call: proc0 samples from before the request.
    fn owner_row(&mut self, row: &'static str, rep: u32, op: u32) -> Result<(), Abort> {
        let Some(arm) = self.arm() else {
            log!("\n").unwrap();
            return self.cleanup(row, rep, None);
        };
        if !self.ready(arm) {
            log!(" ready=0").unwrap();
            return self.cleanup(
                row,
                rep,
                Some(Stimulus {
                    arm,
                    acked: true,
                    early: false,
                }),
            );
        }
        let mut seq = 0;
        let watch = Watch::run(
            |w, at| w.observed(at) || at.wrapping_sub(w.start) >= OWNER_CUTOFF_US,
            || seq = self.post(op, arm),
        );
        let issued = MAILBOX.issued.load(Acquire) == seq;
        let at = MAILBOX.at.load(Relaxed);
        let acked = if cfg!(feature = "end-stop") && op == OP_END {
            let start = now();
            loop {
                let stopped = rp1_rt::status::terminal(1)
                    .is_some_and(|t| t.state == rp1_proto::status::CoreState::Stopped);
                if stopped || since(start) > 100_000 {
                    break stopped;
                }
            }
        } else {
            let start = now();
            while MAILBOX.done.load(Acquire) != seq && since(start) < 100_000 {}
            MAILBOX.done.load(Acquire) == seq
        };
        let r: [u32; 3] = core::array::from_fn(|i| MAILBOX.result[i].load(Relaxed));
        let (pre_armed, rise, owner_tick) = if op == OP_END && cfg!(feature = "end-stop") {
            (u32::from(issued), NO_RISE, 0)
        } else {
            (r[0], r[1], r[2])
        };
        log!(
            " ready=1 issued={} acked={} owner_armed={pre_armed} rise_seen={} rise_to_call_us={} owner_tick={owner_tick}",
            u8::from(issued),
            u8::from(acked),
            u8::from(rise != NO_RISE),
            if rise == NO_RISE { 0 } else { rise },
        )
        .unwrap();
        watch.log(if issued { at } else { watch.start });
        #[cfg(feature = "end-stop")]
        if op == OP_END {
            let terminal = rp1_rt::status::terminal(1);
            log!(
                " stop_state={:?} stop_reason={}",
                terminal.map(|t| t.state),
                terminal.map_or(0, |t| t.reason)
            )
            .unwrap();
        }
        let early = watch.fall.is_none() || reg(CTRL12) != self.run.unwrap().safe().ctrl12;
        self.cleanup(row, rep, Some(Stimulus { arm, acked, early }))
    }

    fn audit(&mut self, rep: u32) -> Result<(), Abort> {
        log!("SOBS_AUDIT rep={rep}").unwrap();
        let Some(arm) = self.arm() else {
            log!("\n").unwrap();
            return self.cleanup("audit", rep, None);
        };
        if !self.ready(arm) {
            log!(" ready=0").unwrap();
            return self.cleanup(
                "audit",
                rep,
                Some(Stimulus {
                    arm,
                    acked: true,
                    early: false,
                }),
            );
        }
        let run = self.run.unwrap();
        let written = run.ctrl12 | FORCE_HIGH;
        let (at, readback) = (Cell::new(0), Cell::new(0));
        // The first sample precedes the write, so its time is compared signed: an unsigned
        // difference from the later write would read as past the cutoff.
        let watch = Watch::run(
            |w, t| {
                w.observed(t)
                    || (w.fall.is_none() && rel(t, at.get()) >= AUDIT_CUTOFF_US as i32)
                    || t.wrapping_sub(w.start) >= AUDIT_CUTOFF_US + OBSERVE_US
            },
            || {
                at.set(now());
                write(CTRL12, written);
                readback.set(reg(CTRL12));
            },
        );
        let (at, readback) = (at.get(), readback.get());
        let ctrl_after = reg(CTRL12);
        // The forced interval: from the write to EN's last high sample, with GPIO22 high in every
        // sample from 2 µs after the write (pad and synchronizer) until EN fell.
        let low_after_write = watch.pwm_low_before_fall.is_some_and(|t| rel(t, at) >= 2);
        log!(
            " ready=1 issued=1 written=0x{written:08x} readback=0x{readback:08x} ctrl_after=0x{ctrl_after:08x} pwm_low_after_write={}",
            u8::from(low_after_write)
        )
        .unwrap();
        watch.log(at);
        let early = watch.fall.is_none() || ctrl_after != run.safe().ctrl12;
        self.cleanup(
            "audit",
            rep,
            Some(Stimulus {
                arm,
                acked: true,
                early,
            }),
        )
    }

    /// The end of every row: the monitor's record, proc0's own trip (a FORCE of every declared
    /// pin), and the check of both pins. Prints the record (ending the row's line) and
    /// `SOBS_CLEANUP`.
    fn cleanup(
        &mut self,
        row: &'static str,
        rep: u32,
        stimulus: Option<Stimulus>,
    ) -> Result<(), Abort> {
        self.mode_quiet();
        let early = stimulus.as_ref().is_none_or(|s| s.early);
        if early {
            self.reporter.trip(CLEANUP_CODE);
        }
        if let Some(stimulus) = &stimulus {
            // The record of the arm's trip: the monitor blocks it at its next tick (S + M).
            let start = now();
            let mut state = self.reporter.state();
            while !(state.state == State::Blocked && state.arm == stimulus.arm)
                && since(start) < 100_000
            {
                state = self.reporter.state();
            }
            let blocked = state.state == State::Blocked && state.arm == stimulus.arm;
            record(blocked, self.reporter.last_trip());
        }
        if !early {
            self.reporter.trip(CLEANUP_CODE);
        }
        // proc0's FORCE is complete when `trip` returns (each store read back).
        let words = Words::now();
        let safe = self.run.map(Words::safe);
        let words_safe = safe.is_some_and(|s| {
            words.ctrl12 == s.ctrl12
                && words.ctrl13 == s.ctrl13
                && words.pad12 == s.pad12
                && words.pad13 == s.pad13
                && words.pad12 & PAD_OD == 0
                && words.pad13 & PAD_OD == 0
        });
        let (mut low, mut high) = (0u32, 0u32);
        let start = now();
        while since(start) < 200 {
            let (pwm, en) = pads();
            if pwm || en {
                high += 1;
            } else {
                low += 1;
            }
        }
        let start = now();
        while self.reporter.state().state != State::Blocked && since(start) < 100_000 {}
        let blocked = self.reporter.state().state == State::Blocked;
        let confirmed = words_safe && high == 0 && low > 0 && blocked;
        log!(
            "SOBS_CLEANUP row={row} rep={rep} early={} ctrl12=0x{:08x} ctrl13=0x{:08x} pad12=0x{:08x} pad13=0x{:08x} words_safe={} low_samples={low} high_samples={high} blocked={} confirmed={}\n",
            u8::from(early), words.ctrl12, words.ctrl13, words.pad12, words.pad13,
            u8::from(words_safe), u8::from(blocked), u8::from(confirmed)
        )
        .unwrap();
        match stimulus {
            _ if !confirmed => Err((row, rep, "cleanup")),
            Some(Stimulus { acked: false, .. }) => Err((row, rep, "owner")),
            _ => Ok(()),
        }
    }
}

/// ` blocked=… trip_arm=… reason=… code_core=… code=… pin=… register=…` and the line's end.
fn record(blocked: bool, trip: Option<Trip>) {
    let blocked = u8::from(blocked);
    let Some(trip) = trip else {
        log!(" blocked={blocked} trip_arm=none reason=none code_core=none code=none pin=none register=none\n").unwrap();
        return;
    };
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
