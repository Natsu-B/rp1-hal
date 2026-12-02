//! S1a lab: the safety outputs without a lease on the bench (`HW-BOUNDS.md` of the campaign).
//!
//! The monitor runs on proc0's SysTick, the backstop on proc1's; proc1 owns `Safe` (GPIO13 EN,
//! GPIO12 PWM). Both outputs loop back to GPIO22/23 through 1 kΩ; the core that is not stopped
//! samples those pads. proc0 runs the rows by itself after boot and logs one `SAFE_*` line per
//! result on UART0; `verify.py` judges the lines.
//!
//! Rows: `pre` (before the first arm), `arm` (release, drive, trip), `old_duty` (no old duty at a
//! release), `owner_stall` / `monitor_stall` (PRIMASK), `release_stop` (the monitor stopped after
//! each access of the release window), `collide` (a trip racing the release), `m2` (W, W_r, M,
//! M'). With an `end-*` feature the image ends with one terminal stimulus instead.
#![no_std]
#![no_main]

mod owner;
mod shared;

use core::sync::atomic::Ordering::Relaxed;
use rp1_hal::{
    clocks::Clocks,
    fugit::MicrosDurationU32,
    log,
    safety::{SafeState, State, lab::STATS},
};
use rp1_rt::{Proc0, Proc1, entry};
use shared::*;

rp1_rt::bind!();

/// S, P (the declaration) in µs.
const S: u32 = 5_000;
const P: u32 = 20_000;
/// A stall far longer than every bound it is checked against.
const STALL_US: u32 = 200_000;
/// Accesses in the release window with one output (`gate::release`, m2..m4).
const RELEASE_ACCESSES: u32 = 10;
const REPEATS: u32 = 20;
const STOP_REPEATS: u32 = 3;
const COLLISIONS: u32 = 50;

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let _en = p.pins.gpio23.into_input();
    let _out = p.pins.gpio22.into_input();
    log!(
        "SAFE_START clk_hz={} s_us={S} p_us={P}\n",
        sys.clocks.sys().raw()
    )
    .ok();
    p.proc1.launch(&mut core).unwrap();
    let reporter = p.safety;
    let mut rows = Rows {
        observer: shared::Edges::new(),
        reporter,
        seq: 0,
    };
    rows.pre();
    rows.arm();
    rows.m2();
    if cfg!(any(
        feature = "end-owner-panic",
        feature = "end-owner-fault",
        feature = "end-monitor-panic",
        feature = "end-monitor-fault"
    )) {
        rows.end();
    }
    for _ in 0..REPEATS {
        rows.old_duty();
    }
    for _ in 0..REPEATS {
        rows.owner_stall();
    }
    for _ in 0..REPEATS {
        rows.monitor_stall();
    }
    for access in 1..=RELEASE_ACCESSES + 1 {
        for _ in 0..STOP_REPEATS {
            rows.release_stop(access);
        }
    }
    for n in 0..COLLISIONS {
        rows.collide(n);
    }
    rows.m2();
    log!("SAFE_END\n").ok();
    loop {
        rows.observer.sample();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, MicrosDurationU32::micros(5_000_000)).unwrap();
    owner::run(&clocks, p)
}

struct Rows {
    /// proc0's observer.
    observer: shared::Edges,
    reporter: rp1_hal::safety::Reporter,
    seq: u32,
}

impl Rows {
    fn state(&self) -> SafeState {
        self.reporter.state()
    }
    /// Sample until `done` or `limit_us`; whether `done` came.
    fn watch(&self, limit_us: u32, mut done: impl FnMut(&Self) -> bool) -> bool {
        let start = now_us();
        loop {
            self.observer.sample();
            if done(self) {
                return true;
            }
            if since(start) > limit_us {
                return false;
            }
        }
    }
    fn wait_state(&self, state: State, limit_us: u32) -> bool {
        self.watch(limit_us, |r| r.state().state == state)
    }
    fn request(&mut self, op: u32) {
        self.seq += 1;
        MAILBOX.request.store(self.seq << 8 | op, Relaxed);
    }
    fn wait_done(&self, limit_us: u32) -> bool {
        self.watch(limit_us, |r| MAILBOX.done.load(Relaxed) == r.seq)
    }
    fn mode(&self, mode: u32, duty: u32) {
        MAILBOX.duty.store(duty, Relaxed);
        MAILBOX.mode.store(mode, Relaxed);
    }
    /// The owner stops asking and trips; the monitor blocks. The next offer comes ≥ 1 s later.
    fn settle_blocked(&mut self) -> bool {
        self.mode(QUIET, 0);
        MAILBOX.trip_after_us.store(0, Relaxed);
        if matches!(
            self.state().state,
            State::Idle | State::Preparing | State::Armed
        ) {
            self.request(OP_TRIP);
            self.wait_done(100_000);
        }
        self.wait_state(State::Blocked, 100_000)
    }
    /// Ask for the next offer and drive `duty`; the arm once Armed.
    fn armed(&mut self, mode: u32, duty: u32) -> Option<u32> {
        self.mode(mode, duty);
        self.wait_state(State::Armed, 3_000_000)
            .then(|| self.state().arm)
    }

    /// Before the first offer is asked for: EN and the PWM pad stay low.
    fn pre(&mut self) {
        self.observer.clear_counts();
        let start = now_us();
        let mut en_high = 0u32;
        let mut out_high = 0u32;
        while since(start) < 300_000 {
            self.observer.sample();
            let pads = read(0x400e_0008);
            en_high += u32::from(pads & (1 << 23) != 0);
            out_high += u32::from(pads & (1 << 22) != 0);
        }
        let s = self.state();
        log!(
            "SAFE_PRE samples={} en_high={en_high} out_high={out_high} state={} arm={}\n",
            self.observer.samples.load(Relaxed),
            s.state as u32,
            s.arm
        )
        .ok();
    }

    /// The first arm: release, half duty for 200 ms, then the owner's trip.
    fn arm(&mut self) {
        let began = now_us();
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        let to_armed = since(began);
        self.observer.clear_counts();
        let en_low_while_armed = {
            let mut low = 0u32;
            let start = now_us();
            while since(start) < 200_000 {
                self.observer.sample();
                low += u32::from(self.observer.en_high.load(Relaxed) == 0);
            }
            low
        };
        let samples = self.observer.samples.load(Relaxed);
        let out_with_en = self.observer.out_with_en.load(Relaxed);
        self.request(OP_TRIP);
        let done = self.wait_done(100_000);
        let blocked = self.wait_state(State::Blocked, 100_000);
        let fell = self
            .observer
            .fell
            .load(Relaxed)
            .wrapping_sub(MAILBOX.trip_at.load(Relaxed));
        log!(
            "SAFE_ARM armed={} arm={} to_armed_us={to_armed} samples={samples} en_low={en_low_while_armed} out_with_en={out_with_en} trip_done={done} blocked={blocked} trip_to_en_low_us={fell}\n",
            arm.is_some(),
            arm.unwrap_or(0)
        )
        .ok();
        self.mode(QUIET, 0);
    }

    /// After an arm that drove 90 %, the next release shows no duty before the owner drives.
    fn old_duty(&mut self) {
        let first = self.armed(ARM_DRIVE, owner::PERIOD_TICKS * 9 / 10);
        self.watch(50_000, |_| false);
        let blocked = self.settle_blocked();
        let second = self.armed(ARM, 0);
        self.observer.clear_counts();
        let mut en_high = 0u32;
        let start = now_us();
        while since(start) < 50_000 {
            self.observer.sample();
            en_high += self.observer.en_high.load(Relaxed);
        }
        log!(
            "SAFE_OLD_DUTY first={} blocked={blocked} second={} samples={} en_high={en_high} out_with_en={}\n",
            first.unwrap_or(0),
            second.unwrap_or(0),
            self.observer.samples.load(Relaxed),
            self.observer.out_with_en.load(Relaxed)
        )
        .ok();
        self.settle_blocked();
    }

    /// The owner core stops (PRIMASK) while Armed and driving: EN falls on progress.
    fn owner_stall(&mut self) {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        MAILBOX.duty.store(STALL_US, Relaxed);
        MAILBOX.mode.store(QUIET, Relaxed);
        self.request(OP_STALL);
        let done = self.wait_done(STALL_US + 100_000);
        let began = MAILBOX.stall_began.load(Relaxed);
        let fell = self.observer.fell.load(Relaxed).wrapping_sub(began);
        let s = self.state();
        log!(
            "SAFE_OWNER_STALL arm={} done={done} stall_to_en_low_us={fell} en_high_now={} state={} state_arm={} reason={}\n",
            arm.unwrap_or(0),
            self.observer.en_high.load(Relaxed),
            s.state as u32,
            s.arm,
            rp1_hal::safety::lab::trip_reason()
        )
        .ok();
        self.settle_blocked();
    }

    /// The monitor core stops (PRIMASK) while Armed: the backstop on proc1 reports the stall and
    /// forces; the first tick after it blocks.
    fn monitor_stall(&mut self) {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        let began = now_us();
        stall(STALL_US);
        let after = self.state();
        let ticks = STATS.ticks[0].load(Relaxed);
        self.watch(2 * S, |r| {
            STATS.ticks[0].load(Relaxed).wrapping_sub(ticks) >= 2 && r.state().arm != 0
        });
        let next = self.state();
        let fell = MAILBOX.observer.fell.load(Relaxed).wrapping_sub(began);
        log!(
            "SAFE_MONITOR_STALL arm={} stall_to_en_low_us={fell} state_at_resume={} next_state={} next_arm={}\n",
            arm.unwrap_or(0),
            after.state as u32,
            next.state as u32,
            next.arm
        )
        .ok();
        self.settle_blocked();
    }

    /// The monitor core stops for STALL_US right after access `access` of the release window
    /// (beyond the window: a control that must release).
    fn release_stop(&mut self, access: u32) {
        STATS.stall_us.store(STALL_US, Relaxed);
        STATS.stopped_at.store(0, Relaxed);
        STATS.stop_after.store(access, Relaxed);
        let rose_before = MAILBOX.observer.rose.load(Relaxed);
        self.mode(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        // This thread is frozen with the monitor core during the stall; the next offer is 1 s
        // after the last, so stopping the owner's requests here keeps it from asking again.
        let settled = self.watch(3_000_000, |r| {
            STATS.stopped_at.load(Relaxed) != 0 || r.state().state == State::Armed
        });
        self.mode(QUIET, 0);
        STATS.stop_after.store(0, Relaxed);
        let ticks = STATS.ticks[0].load(Relaxed);
        self.watch(3 * S, |_| {
            STATS.ticks[0].load(Relaxed).wrapping_sub(ticks) >= 2
        });
        let s = self.state();
        // Raw TIMER words (µs, low 32 bits): the verifier places EN's last rise and fall
        // against the stall.
        log!(
            "SAFE_RELEASE_STOP access={access} settled={settled} stopped_at={} began={} ended={} en_rose={} rose={} fell={} en_high_now={} state={} arm={}\n",
            STATS.stopped_at.load(Relaxed),
            STATS.stall_began.load(Relaxed),
            STATS.stall_ended.load(Relaxed),
            MAILBOX.observer.rose.load(Relaxed) != rose_before,
            MAILBOX.observer.rose.load(Relaxed),
            MAILBOX.observer.fell.load(Relaxed),
            MAILBOX.observer.en_high.load(Relaxed),
            s.state as u32,
            s.arm
        )
        .ok();
        self.settle_blocked();
    }

    /// The owner trips 0..3S after asking for an offer, racing the preparation and release.
    fn collide(&mut self, n: u32) {
        let delay = 1 + (n * 7_919) % (3 * S);
        MAILBOX.trip_after_us.store(delay, Relaxed);
        let trips = MAILBOX.trip_at.load(Relaxed);
        self.mode(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        let tripped = self.watch(3_000_000, |_| MAILBOX.trip_at.load(Relaxed) != trips);
        self.mode(QUIET, 0);
        MAILBOX.trip_after_us.store(0, Relaxed);
        // After the trip: EN must not be high later than the release window allows.
        let trip_at = MAILBOX.trip_at.load(Relaxed);
        let mut late_high = 0u32;
        let start = now_us();
        while since(start) < 6 * S {
            self.observer.sample();
            if self.observer.en_high.load(Relaxed) != 0 && now_us().wrapping_sub(trip_at) > 1_000 {
                late_high += 1;
            }
        }
        let s = self.state();
        log!(
            "SAFE_COLLIDE n={n} delay_us={delay} tripped={tripped} late_en_high={late_high} state={} arm={}\n",
            s.state as u32,
            s.arm
        )
        .ok();
        self.settle_blocked();
    }

    /// Measurement 2: W (FORCE, thread, shared SRAM and ISRAM code), W_r, M, M'.
    fn m2(&mut self) {
        self.request(OP_FORCE_CYCLES);
        let done = self.wait_done(1_000_000);
        let w = FORCE_CYCLES.0.each_ref().map(|w| w.load(Relaxed));
        log!(
            "SAFE_M2 done={done} w_sram_min={} w_sram_max={} w_isram_min={} w_isram_max={} wr_max={} releases={} m_max={} m_prime_max={} monitor_ticks={} backstop_ticks={}\n",
            w[0],
            w[1],
            w[2],
            w[3],
            STATS.release_max.load(Relaxed),
            STATS.releases.load(Relaxed),
            STATS.entry_max[0].load(Relaxed),
            STATS.entry_max[1].load(Relaxed),
            STATS.ticks[0].load(Relaxed),
            STATS.ticks[1].load(Relaxed)
        )
        .ok();
    }

    /// One terminal stimulus (feature `end-*`): the core ends while Armed and driving; the
    /// other core sees EN fall.
    fn end(&mut self) -> ! {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        let kind = if cfg!(feature = "end-owner-panic") {
            "owner_panic"
        } else if cfg!(feature = "end-owner-fault") {
            "owner_fault"
        } else if cfg!(feature = "end-monitor-panic") {
            "monitor_panic"
        } else {
            "monitor_fault"
        };
        log!("SAFE_END_BEGIN kind={kind} arm={}\n", arm.unwrap_or(0)).ok();
        if cfg!(any(
            feature = "end-owner-panic",
            feature = "end-owner-fault"
        )) {
            self.request(if cfg!(feature = "end-owner-panic") {
                OP_PANIC
            } else {
                OP_FAULT
            });
            self.watch(100_000, |_| false);
            let began = MAILBOX.stall_began.load(Relaxed);
            let fell = self.observer.fell.load(Relaxed).wrapping_sub(began);
            log!(
                "SAFE_END_RESULT kind={kind} end_to_en_low_us={fell} en_high_now={} state={}\n",
                self.observer.en_high.load(Relaxed),
                self.state().state as u32
            )
            .ok();
            loop {
                self.observer.sample();
            }
        }
        // The monitor core ends here; proc1 observes and logs (`owner::monitor_ended`).
        self.request(OP_WATCH_MONITOR_END);
        self.wait_done(100_000);
        if cfg!(feature = "end-monitor-panic") {
            owner::end_with_panic()
        }
        owner::end_with_fault()
    }
}
