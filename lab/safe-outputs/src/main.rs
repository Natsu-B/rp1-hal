//! S1a lab: the safety outputs without a lease on the bench (`HW-BOUNDS.md`).
//!
//! The monitor runs on proc0's SysTick, the backstop on proc1's; proc1 owns `Safe` (GPIO13 EN,
//! GPIO12 PWM). Both outputs loop back to GPIO22/23 through 1 kΩ; the core that is not stopped
//! samples those pads. proc0 runs the rows by itself after boot and logs one `SAFE_*` line per
//! result on UART0; `verify.py` judges the lines.
//!
//! Before `platform::prepare`, `clock` times the monitor's ticks while clk_sys is XOSC (period
//! 4S, no arm offered) and right after the switch (S). Windows: `normal` (arms, drives and
//! trips only; half of its arms released while proc1 runs its capture loop) gives M, M', W_r and
//! W, the ticks against SysTick (`schedule`) and the turn of proc1's collision capture (`loop`);
//! `fault` holds every stimulus row and is reported, not used for bounds. `gaps` reports how
//! far apart proc1's capture samples were. Rows: `pre`, `arm`, `old_duty`,
//! `owner_stall` / `monitor_stall` (PRIMASK), `release_stop` (the monitor stopped after each
//! access of the release window), `collide` (a trip racing the release), `unacked` (the monitor
//! stopped with an unacknowledged trip). With an `end-*` feature the image ends with one
//! terminal stimulus after the normal window instead. Everything after the normal window waits
//! for the runner's word that Linux has booted (`linux`): proc0 serves SCMI.
#![no_std]
#![no_main]

mod owner;
mod probe;
mod shared;
mod sweep;
mod ticks;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Relaxed, Release},
};
use probe::STATS;
use rp1_hal::{
    clocks::Clocks,
    fugit::MicrosDurationU32,
    log,
    safety::{SafeState, State},
};
use rp1_rt::{Proc0, Proc1, entry};
use shared::*;

rp1_rt::bind!();

/// S, P (the declaration) in µs.
const S: u32 = 5_000;
const P: u32 = 20_000;
/// clk_sys (the declaration): SysTick cycles per µs.
const CYCLES_PER_US: u32 = 200;
/// A stall far longer than every bound it is checked against. Linux's SCMI requests time out
/// after 30 ms (mailbox transport), so these stalls run only inside `SAFE_SCMI_HOLD_*`.
const STALL_US: u32 = 200_000;
/// The unacknowledged trip's stall: above its bound S + M' + W, below Linux's SCMI timeout.
const UNACKED_STALL_US: u32 = 20_000;
/// The lab word (link page 0x3ec0..0x3eff) the runner sets once Linux has booted; the rows that
/// stop proc0, which serves SCMI, wait for it.
const LINUX_READY: usize = rp1_proto::lab::slot(0x24);
const LINUX_READY_MAGIC: u32 = u32::from_le_bytes(*b"LNXU");
const LINUX_WAIT_US: u32 = 600_000_000;
/// Accesses in the release window with one output (`gate::release`, m2..m4).
const RELEASE_ACCESSES: u32 = 11;
/// The access of the release window that stores EN's RUN word: after the two latch reads and
/// each output's CTRL store and readback (`gate::release`).
const EN_RUN_ACCESS: u32 = 2 + 2 + 1;
const REPEATS: u32 = 20;
const STOP_REPEATS: u32 = 3;
/// The normal window's arms besides the first: plain ones, and as many released while proc1
/// runs its collision capture, whose APB reads race the window as in the fault window's
/// collisions. With the first arm, 41 windows give W_r (HW-BOUNDS.md §1).
const NORMAL_ARMS: u32 = 20;
const NORMAL_CONTENDED: u32 = 20;
/// How long the monitor's ticks are timed before `platform::prepare` (at least four intervals
/// of 4S) and after it (ten of S).
const BEFORE_PREPARE_US: u32 = 120_000;
const AFTER_PREPARE_US: u32 = 60_000;
/// `Stats::window` values.
const NORMAL: u32 = 1;
const FAULT: u32 = 2;

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let (before, en_high, offered) = before_prepare(&p.safety);
    let prepared = rp1::platform::prepare(&mut core, p.platform).unwrap();
    let after = ticks::watch(AFTER_PREPARE_US, || {});
    let sys = prepared.start().unwrap();
    let _en = p.pins.gpio23.into_input();
    let _out = p.pins.gpio22.into_input();
    log!(
        "SAFE_START clk_hz={} s_us={S} p_us={P} en_run_access={EN_RUN_ACCESS}\n",
        sys.clocks.sys().raw()
    )
    .ok();
    log!(
        "SAFE_CLOCK before_ticks={} before_n={} before_min_us={} before_max_us={} before_en_high={en_high} before_offered={offered} after_ticks={} after_n={} after_min_us={} after_max_us={}\n",
        before.ticks,
        before.n,
        before.min_us,
        before.max_us,
        after.ticks,
        after.n,
        after.min_us,
        after.max_us
    )
    .ok();
    // A word left by an earlier boot must not count as this boot's Linux.
    linux_ready().store(0, Relaxed);
    p.proc1.launch(&mut core).unwrap();
    let mut rows = Rows {
        observer: shared::Edges::new(),
        reporter: p.safety,
        seq: 0,
        aims: [None; sweep::AIMS as usize],
        sweep: None,
        turn_us: 0,
    };
    rows.pre();
    STATS.window.store(NORMAL, Relaxed);
    rows.arm();
    rows.normal_load();
    rows.m2("normal", true);
    rows.schedule("normal");
    rows.loop_cycles();
    if !rows.wait_linux() {
        loop {
            rows.observer.sample();
        }
    }
    if cfg!(any(
        feature = "end-owner-panic",
        feature = "end-owner-fault",
        feature = "end-monitor-panic",
        feature = "end-monitor-fault"
    )) {
        rows.end();
    }
    STATS.window.store(FAULT, Relaxed);
    for rep in 0..REPEATS {
        rows.old_duty(rep);
    }
    rows.gaps("old_duty", CAPTURE_OLD_DUTY);
    for rep in 0..REPEATS {
        rows.owner_stall(rep);
    }
    // Stalls longer than Linux's SCMI timeout: the verifier allows SCMI timeouts only between
    // these two lines.
    log!("SAFE_SCMI_HOLD_BEGIN stall_us={STALL_US}\n").ok();
    for rep in 0..REPEATS {
        rows.monitor_stall(rep);
    }
    for access in 1..=RELEASE_ACCESSES + 1 {
        for rep in 0..STOP_REPEATS {
            rows.release_stop(access, rep);
        }
    }
    log!("SAFE_SCMI_HOLD_END\n").ok();
    for n in 0..sweep::AIMS + sweep::SWEPT {
        rows.collide(n);
    }
    rows.gaps("collide", CAPTURE_COLLIDE);
    for rep in 0..REPEATS {
        rows.unacked(rep);
    }
    rows.m2("fault", false);
    rows.schedule("fault");
    log!("SAFE_END\n").ok();
    loop {
        rows.observer.sample();
    }
}

/// The monitor's ticks while clk_sys is still XOSC, and the turns that saw EN's pad high or the
/// state offering, preparing or armed. EN is read at its own pad: the loopback pads are set up
/// only after `prepare`.
fn before_prepare(reporter: &rp1_hal::safety::Reporter) -> (ticks::Intervals, u32, u32) {
    let (mut en_high, mut offered) = (0, 0);
    let intervals = ticks::watch(BEFORE_PREPARE_US, || {
        en_high += u32::from(read(0x400e_0008) & (1 << 13) != 0);
        offered += u32::from(matches!(
            reporter.state().state,
            State::Idle | State::Preparing | State::Armed
        ));
    });
    (intervals, en_high, offered)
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
    /// The collisions' calibration trips, then their sweep.
    aims: [Option<sweep::Aim>; sweep::AIMS as usize],
    sweep: Option<sweep::Sweep>,
    /// The longest turn of proc1's capture loop (`SAFE_LOOP`), whole µs up.
    turn_us: u32,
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
    /// Request `op` with `arg`; its number.
    fn request(&mut self, op: u32, arg: u32) -> u32 {
        self.seq += 1;
        MAILBOX.arg.store(arg, Relaxed);
        MAILBOX.request.store(self.seq << 8 | op, Release);
        self.seq
    }
    /// The result of request `seq`, published after the owner ran it to the end.
    fn result(&self, seq: u32, limit_us: u32) -> Option<[u32; RESULT_WORDS]> {
        let mut result = None;
        self.watch(limit_us, |_| {
            result = result_of(seq);
            result.is_some()
        });
        result
    }
    fn mode(&self, mode: u32, duty: u32) {
        MAILBOX.duty.store(duty, Relaxed);
        MAILBOX.mode.store(mode, Relaxed);
    }
    /// The owner stops asking and trips; the monitor blocks. The next offer comes ≥ 1 s later.
    fn settle_blocked(&mut self) -> bool {
        self.mode(QUIET, 0);
        if matches!(
            self.state().state,
            State::Idle | State::Preparing | State::Armed
        ) {
            let seq = self.request(OP_TRIP, 0);
            self.result(seq, 100_000);
        }
        self.wait_state(State::Blocked, 100_000)
    }
    /// Ask for the next offer and drive `duty`; the arm once Armed.
    fn armed(&mut self, mode: u32, duty: u32) -> Option<u32> {
        self.mode(mode, duty);
        self.wait_state(State::Armed, 3_000_000)
            .then(|| self.state().arm)
    }
    fn reason(&self) -> u32 {
        self.reporter
            .last_trip()
            .and_then(|t| t.reason)
            .map_or(0, |r| r as u32)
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
        let mut low = 0u32;
        let start = now_us();
        while since(start) < 200_000 {
            self.observer.sample();
            low += u32::from(self.observer.en_high.load(Relaxed) == 0);
        }
        let samples = self.observer.samples.load(Relaxed);
        let out_with_en = self.observer.out_with_en.load(Relaxed);
        let seq = self.request(OP_TRIP, 0);
        let trip_at = self.result(seq, 100_000).map_or(0, |r| r[0]);
        let blocked = self.wait_state(State::Blocked, 100_000);
        let code = self
            .reporter
            .last_trip()
            .and_then(|t| t.code)
            .map_or(0, |c| c.code);
        log!(
            "SAFE_ARM req={seq} armed={} arm={} to_armed_us={to_armed} samples={samples} en_low={low} out_with_en={out_with_en} trip_at={trip_at} blocked={blocked} fell={} reason={} code={code}\n",
            arm.is_some(),
            arm.unwrap_or(0),
            self.observer.fell.load(Relaxed),
            self.reason()
        )
        .ok();
        self.mode(QUIET, 0);
    }

    /// The normal window: arms that drive and end in the owner's trip, nothing injected. In
    /// half of them proc1 runs its collision capture from asking until 6S after a trip 3S after
    /// asking, so their windows race its APB reads.
    fn normal_load(&mut self) {
        for _ in 0..NORMAL_ARMS {
            self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
            self.watch(300_000, |_| false);
            self.settle_blocked();
        }
        for _ in 0..NORMAL_CONTENDED {
            let seq = self.request(OP_ARM_CONTENDED, sweep::AIM_DELAY_US);
            self.result(seq, 4_000_000);
            self.settle_blocked();
        }
    }

    /// Measurement 2 of a window: the ticks against their schedule (M, M', missed ticks),
    /// the releases (W_r), and in the normal window W.
    fn m2(&mut self, window: &str, with_w: bool) {
        let (seq, w) = if with_w {
            let seq = self.request(OP_FORCE_CYCLES, 0);
            (seq, self.result(seq, 1_000_000).unwrap_or(NO_RESULT))
        } else {
            (0, NO_RESULT)
        };
        let [m, b] = &STATS.ticks;
        let r = &STATS.releases;
        // The monitor stamps W_r on this core, proc1 stamps W: each with its own pair cost.
        let wr_stamp = probe::stamp_pair_cost();
        log!(
            "SAFE_M2 window={window} req={seq} counter=systick_cvr wr_stamp_min={} wr_stamp_max={} w_stamp_min={} w_stamp_max={} window_id={} m_window={} monitor_ticks={} monitor_missed={} m_max_us={} m_early_us={} b_window={} backstop_ticks={} backstop_missed={} m_prime_max_us={} m_prime_early_us={} r_window={} releases={} wr_min={} wr_max={} forced_m2={} m2_max={} forced_m4={} m4_max={} m4_enable_max={} w_sram_n={} w_sram_min={} w_sram_max={} w_isram_n={} w_isram_min={} w_isram_max={}\n",
            wr_stamp.0,
            wr_stamp.1,
            w[6],
            w[7],
            STATS.window.load(Relaxed),
            m.window.load(Relaxed),
            m.ticks.load(Relaxed),
            m.missed.load(Relaxed),
            m.delay_max_us.load(Relaxed),
            m.early_max_us.load(Relaxed),
            b.window.load(Relaxed),
            b.ticks.load(Relaxed),
            b.missed.load(Relaxed),
            b.delay_max_us.load(Relaxed),
            b.early_max_us.load(Relaxed),
            r.window.load(Relaxed),
            r.count.load(Relaxed),
            r.min_cycles.load(Relaxed),
            r.max_cycles.load(Relaxed),
            r.forced_m2.load(Relaxed),
            r.m2_max_cycles.load(Relaxed),
            r.forced_m4.load(Relaxed),
            r.m4_max_cycles.load(Relaxed),
            r.m4_enable_max_cycles.load(Relaxed),
            w[0],
            w[1],
            w[2],
            w[3],
            w[4],
            w[5]
        )
        .ok();
    }

    /// Wait for the runner's word that Linux has booted; false if it did not come.
    fn wait_linux(&self) -> bool {
        log!("SAFE_LINUX_WAIT\n").ok();
        let start = now_us();
        let ready = self.watch(LINUX_WAIT_US, |_| {
            linux_ready().load(Relaxed) == LINUX_READY_MAGIC
        });
        log!(
            "SAFE_LINUX_READY waited_us={} ready={} word={}\n",
            since(start),
            u32::from(ready),
            linux_ready().load(Relaxed)
        )
        .ok();
        ready
    }

    /// The ticks of a window against SysTick itself: each core's largest latency from the
    /// counter's wrap and handler span (cycles), and how far the TIMER schedule of M2 strayed
    /// from that latency (µs). A schedule that strayed makes M2's M an offset, not a delay.
    fn schedule(&mut self, window: &str) {
        let [m, b] = &STATS.ticks;
        log!(
            "SAFE_SCHEDULE window={window} m_latency_max_cycles={} m_span_max_cycles={} m_anchor_over_us={} m_anchor_under_us={} b_latency_max_cycles={} b_span_max_cycles={} b_anchor_over_us={} b_anchor_under_us={}\n",
            m.latency_max_cycles.load(Relaxed),
            m.span_max_cycles.load(Relaxed),
            m.anchor_over_us.load(Relaxed),
            m.anchor_under_us.load(Relaxed),
            b.latency_max_cycles.load(Relaxed),
            b.span_max_cycles.load(Relaxed),
            b.anchor_over_us.load(Relaxed),
            b.anchor_under_us.load(Relaxed)
        )
        .ok();
    }

    /// The turn of proc1's collision capture without interrupts (cycles): with the backstop's
    /// span and a FORCE, the longest gap that capture can have.
    fn loop_cycles(&mut self) {
        let seq = self.request(OP_LOOP_CYCLES, 0);
        let r = self.result(seq, 1_000_000).unwrap_or(NO_RESULT);
        self.turn_us = r[2].div_ceil(CYCLES_PER_US);
        log!(
            "SAFE_LOOP req={seq} n={} min_cycles={} max_cycles={}\n",
            r[0],
            r[1],
            r[2]
        )
        .ok();
    }

    /// The gaps between proc1's samples in every capture of one kind so far.
    fn gaps(&mut self, capture: &str, which: u32) {
        let seq = self.request(OP_GAPS, which);
        let g = self.result(seq, 100_000).unwrap_or(NO_RESULT);
        log!(
            "SAFE_GAPS capture={capture} req={seq} le1={} le3={} le7={} le15={} le31={} le63={} le127={} le255={} more={} max_us={}\n",
            g[0],
            g[1],
            g[2],
            g[3],
            g[4],
            g[5],
            g[6],
            g[7],
            g[8],
            g[9]
        )
        .ok();
    }

    /// The old arm drove 90 % and that waveform was at the pads (proc1 saw it); the next
    /// release, captured by proc1 from before it asks for the arm, shows no PWM while EN is
    /// high.
    fn old_duty(&mut self, rep: u32) {
        let first = self.armed(ARM_DRIVE, owner::PERIOD_TICKS * 9 / 10);
        let present_req = self.request(OP_PRESENT, 0);
        let present = self.result(present_req, 200_000).unwrap_or(NO_RESULT);
        let blocked = self.settle_blocked();
        let capture_req = self.request(OP_CAPTURE_NEXT, 0);
        let capture = self.result(capture_req, 4_000_000).unwrap_or(NO_RESULT);
        log!(
            "SAFE_OLD_DUTY rep={rep} first={} present_req={present_req} present_samples={} present_en_high={} present_out={} present_gap_us={} blocked={blocked} capture_req={capture_req} second={} rose={} samples={} out_with_en={} gap_us={} rise_at={}\n",
            first.unwrap_or(0),
            present[0],
            present[1],
            present[2],
            present[3],
            capture[0],
            capture[1],
            capture[2],
            capture[3],
            capture[4],
            capture[5]
        )
        .ok();
        self.settle_blocked();
    }

    /// The owner core stops (PRIMASK) while Armed and driving: EN falls on progress.
    fn owner_stall(&mut self, rep: u32) {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        MAILBOX.mode.store(QUIET, Relaxed);
        let seq = self.request(OP_STALL, STALL_US);
        let r = self.result(seq, STALL_US + 100_000).unwrap_or(NO_RESULT);
        let s = self.state();
        log!(
            "SAFE_OWNER_STALL rep={rep} arm={} req={seq} done={} began={} ended={} fell={} en_high_now={} state={} state_arm={} reason={}\n",
            arm.unwrap_or(0),
            u32::from(r[1] != 0),
            r[0],
            r[1],
            self.observer.fell.load(Relaxed),
            self.observer.en_high.load(Relaxed),
            s.state as u32,
            s.arm,
            self.reason()
        )
        .ok();
        self.settle_blocked();
    }

    /// The monitor core stops (PRIMASK) while Armed: the backstop on proc1 reports the stall and
    /// forces; the first tick after it blocks.
    fn monitor_stall(&mut self, rep: u32) {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        let (began, ended) = stall(STALL_US);
        let after = self.state();
        let ticks = STATS.ticks[0].ticks.load(Relaxed);
        self.watch(2 * S, |r| {
            STATS.ticks[0].ticks.load(Relaxed).wrapping_sub(ticks) >= 2 && r.state().arm != 0
        });
        let next = self.state();
        log!(
            "SAFE_MONITOR_STALL rep={rep} arm={} began={began} ended={ended} fell={} state_at_resume={} next_state={} next_arm={}\n",
            arm.unwrap_or(0),
            MAILBOX.observer.fell.load(Relaxed),
            after.state as u32,
            next.state as u32,
            next.arm
        )
        .ok();
        self.settle_blocked();
    }

    /// The monitor core stops for STALL_US right after access `access` of the release window
    /// (beyond the window: a control that must release).
    fn release_stop(&mut self, access: u32, rep: u32) {
        STATS.stall_us.store(STALL_US, Relaxed);
        STATS.stopped_at.store(0, Relaxed);
        STATS.stopped_after_run.store(0, Relaxed);
        STATS.stop_after.store(access, Relaxed);
        let r = &STATS.releases;
        let (m2, m4) = (r.forced_m2.load(Relaxed), r.forced_m4.load(Relaxed));
        let rose_before = MAILBOX.observer.rose.load(Relaxed);
        self.mode(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        // This thread is frozen with the monitor core during the stall; the next offer is 1 s
        // after the last, so stopping the owner's requests here keeps it from asking again.
        let settled = self.watch(3_000_000, |r| {
            STATS.stopped_at.load(Relaxed) != 0 || r.state().state == State::Armed
        });
        self.mode(QUIET, 0);
        STATS.stop_after.store(0, Relaxed);
        let ticks = STATS.ticks[0].ticks.load(Relaxed);
        self.watch(3 * S, |_| {
            STATS.ticks[0].ticks.load(Relaxed).wrapping_sub(ticks) >= 2
        });
        let s = self.state();
        // Raw TIMER words (µs, low 32 bits): the verifier places EN's last rise and fall
        // against the stall; `en_run` says whether EN's RUN word was stored before it.
        log!(
            "SAFE_RELEASE_STOP access={access} rep={rep} settled={settled} stopped_at={} en_run={} forced_m2={} forced_m4={} began={} ended={} en_rose={} rose={} fell={} en_high_now={} state={} arm={}\n",
            STATS.stopped_at.load(Relaxed),
            STATS.stopped_after_run.load(Relaxed),
            r.forced_m2.load(Relaxed).wrapping_sub(m2),
            r.forced_m4.load(Relaxed).wrapping_sub(m4),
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

    /// The owner asks for the next offer and trips: the first `sweep::AIMS` trips 3S later,
    /// after the release, to place it; the rest swept across the release's tick (`sweep`). The
    /// monitor counts the releases whose PRIMASK window forced (m2, m4). proc1 captures EN from
    /// before it asks until `COLLIDE_WATCH_US` after the trip: this core, the monitor's, cannot
    /// sample inside a release window.
    fn collide(&mut self, n: u32) {
        let (delay, plan, offset) = match n.checked_sub(sweep::AIMS) {
            None => (sweep::AIM_DELAY_US, None, 0),
            Some(i) => {
                let (aims, turn) = (self.aims, self.turn_us);
                let plan = *self
                    .sweep
                    .get_or_insert_with(|| sweep::Sweep::plan(&aims, turn, now_us()));
                (plan.delay(i), Some(plan), plan.offset(i))
            }
        };
        let r = &STATS.releases;
        let (m2, m4) = (r.forced_m2.load(Relaxed), r.forced_m4.load(Relaxed));
        let seq = self.request(OP_ARM_TRIP, delay);
        let capture = self.result(seq, 4_000_000).unwrap_or(NO_RESULT);
        if n < sweep::AIMS {
            self.aims[n as usize] = aim_of(&capture);
        }
        let s = self.state();
        let plan = plan.unwrap_or(sweep::Sweep {
            aim: 0,
            lo: 0,
            hi: 0,
            seed: 0,
        });
        log!(
            "SAFE_COLLIDE n={n} req={seq} delay_us={delay} aim_us={} lo_us={} hi_us={} seed={} offset_us={offset} arm={} asked_at={} trip_at={} before_trip_at={} observed_from={} observed_until={} samples={} max_gap_us={} high_samples={} last_high_at={} release_ran={} release_entry={} release_end={} forced_m2={} forced_m4={} state={} arm_after={}\n",
            plan.aim,
            plan.lo,
            plan.hi,
            plan.seed,
            capture[0],
            capture[1],
            capture[2],
            capture[3],
            capture[4],
            capture[5],
            capture[6],
            capture[7],
            capture[8],
            capture[9],
            capture[10],
            capture[11],
            capture[12],
            r.forced_m2.load(Relaxed).wrapping_sub(m2),
            r.forced_m4.load(Relaxed).wrapping_sub(m4),
            s.state as u32,
            s.arm
        )
        .ok();
        self.settle_blocked();
    }

    /// The monitor core stops with an unacknowledged trip of the owner, and a RUN word lands
    /// over the trip's FORCE: the backstop forces again within S + M' + W.
    fn unacked(&mut self, rep: u32) {
        let arm = self.armed(ARM_DRIVE, owner::PERIOD_TICKS / 2);
        self.watch(20_000, |_| false);
        let seq = self.request(OP_UNACKED, 0);
        self.watch(100_000, |_| MAILBOX.ready.load(Relaxed) == seq);
        MAILBOX.stimulus_at.store(now_us(), Relaxed);
        let (began, ended) = stall(UNACKED_STALL_US);
        let r = self.result(seq, 200_000).unwrap_or(NO_RESULT);
        self.wait_state(State::Blocked, 3 * S);
        let s = self.state();
        log!(
            "SAFE_UNACKED rep={rep} arm={} req={seq} over_at={} fell={} en_high_now={} began={began} ended={ended} state={} state_arm={} reason={}\n",
            arm.unwrap_or(0),
            r[0],
            r[1],
            r[2],
            s.state as u32,
            s.arm,
            self.reason()
        )
        .ok();
        self.settle_blocked();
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
            MAILBOX.stimulus_at.store(0, Relaxed);
            let seq = self.request(
                if cfg!(feature = "end-owner-panic") {
                    OP_PANIC
                } else {
                    OP_FAULT
                },
                0,
            );
            self.watch(200_000, |_| false);
            let state = rp1_rt::status::terminal(1).map_or(0, |t| t.state.word());
            log!(
                "SAFE_END_RESULT kind={kind} req={seq} ended_core={} core_state={state} began={} fell={} en_high_now={} state={}\n",
                1,
                MAILBOX.stimulus_at.load(Relaxed),
                self.observer.fell.load(Relaxed),
                self.observer.en_high.load(Relaxed),
                self.state().state as u32
            )
            .ok();
            loop {
                self.observer.sample();
            }
        }
        // The monitor core ends here; proc1 observes and logs (`owner::monitor_ended`).
        let seq = self.request(OP_WATCH_MONITOR_END, 0);
        self.watch(100_000, |_| MAILBOX.ready.load(Relaxed) == seq);
        if cfg!(feature = "end-monitor-panic") {
            owner::end_with_panic()
        }
        owner::end_with_fault()
    }
}

/// A calibration trip's place of the release (`OP_ARM_TRIP`'s result), if a release window
/// ran and ended before the trip.
fn aim_of(capture: &[u32; RESULT_WORDS]) -> Option<sweep::Aim> {
    let [_, asked_at, trip_at, .., ran, entry, end] = *capture;
    let (entry_after_ask, reach) = (entry.wrapping_sub(asked_at), end.wrapping_sub(entry));
    let before_trip = (trip_at.wrapping_sub(end) as i32) > 0;
    let placed = ran == 1 && before_trip && entry_after_ask < sweep::AIM_DELAY_US && reach < S;
    placed.then_some(sweep::Aim {
        entry_after_ask,
        reach,
    })
}

fn linux_ready() -> &'static AtomicU32 {
    // SAFETY: the link page is mapped for the image's life, and its lab words are this
    // image's (docs/protocol.md); Linux writes the word only after rp1boot handed over.
    unsafe { &*((rp1_proto::LINK_START as usize + LINUX_READY) as *const AtomicU32) }
}
