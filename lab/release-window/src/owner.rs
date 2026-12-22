//! proc1: the owner. Runs the rows of README.md "The row engine" and the recorder (program L on
//! PIO SM0/SM1, DMA into the pool slot and SM1_MEMORY), stamps CPU actions with (TIMER, SysTick CVR,
//! TIMER), and prints every record after the row's capture ended. The record grammar is in
//! `verify.py`'s docstring.
use crate::monitor::{self, MAILBOX};
use crate::out::Out;
use crate::{RIO_OE, RIO_SYNC_IN, ctrl, inputs_low, now32, outputs_forced, pad, reg, rp1};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use rp1_hal::{
    Try,
    clocks::Clocks,
    dma::{Lease, PioTransfer, Pool},
    gpio::PadConfig,
    pio::{Buffers, PIOBuilder, PIOExt, Pins, SyncStart, pio_asm},
    pwm::{Config, DutyTicks},
    safety::{Phase, PwmOutput, Safe, State},
    timer::{Deadline, Duration, Timer, WaitTimer},
};

#[cfg(not(feature = "slow"))]
mod image {
    pub const NAME: &str = "fast";
    pub const R: u32 = 2_503;
    pub const STALE: u32 = 1_502;
    pub const CHECK: u32 = 751;
    pub const SETTLE_US: u32 = 101;
    pub const K: u64 = 8;
    pub const H: u64 = 8;
    pub const K2: u64 = 16;
    pub const RELEASE: u32 = 60;
    pub const CONTROL: u32 = 10;
    pub const EVERY: u32 = 7;
    pub const BAND_HI_US: u32 = SETTLE_US + 25;
}
#[cfg(feature = "slow")]
mod image {
    pub const NAME: &str = "slow";
    pub const R: u32 = 185_003;
    pub const STALE: u32 = 111_002;
    pub const CHECK: u32 = 55_501;
    pub const SETTLE_US: u32 = 7_401;
    pub const K: u64 = 4;
    pub const H: u64 = 3;
    pub const K2: u64 = 4;
    pub const RELEASE: u32 = 40;
    pub const CONTROL: u32 = 5;
    pub const EVERY: u32 = 9;
    pub const BAND_HI_US: u32 = SETTLE_US + R / 5 / 50;
}
use image::*;

const ROWS: u32 = RELEASE + CONTROL + 2;
/// One PWM period in clk_sys cycles (one tick = 4 cycles).
const FOUR_R: u64 = 4 * R as u64;
const CYCLES_PER_US: u64 = 200;
const N0: u32 = 0x000F_FFFF;
const TAG_LOW: u32 = !N0;
const SENTINEL: u32 = 0xFFFF_FFFE;
const POISON: u32 = 0x8000_0001;
const E0: usize = 560;
const E1: usize = 256;
const PERIOD: u32 = 1_000_000;
const REF_CODE: u16 = 0x5a;
/// The owner's own trip when proc0 does not confirm a cleanup or answer a final request: the
/// fallback through the product gate on the surviving core.
const FALLBACK_CODE: u16 = 0x5e;
/// Owner-local bit of a cleanup result: the owner tripped itself (`FALLBACK_CODE`).
const FALLBACK: u32 = 1 << 8;
/// Control steps (duty ticks, periods); step 6 is `zero`.
const STEPS: [(u32, u64); 6] = [(STALE, 8), (100, 16), (10, 16), (2, 16), (STALE, 4), (0, 4)];

const SYST_CSR: usize = 0xe000_e010;
const SYST_RVR: usize = 0xe000_e014;
const SYST_CVR: usize = 0xe000_e018;
const TIMER_CTRL: usize = 0x4017_4000;
const TIMER_CYCLES: usize = 0x4017_4004;
const PIO_FDEBUG: usize = 0xf000_0008;
/// PIO IRQ (flags, write 1 to clear), IRQ_FORCE, and SM0's ADDR (SMs 0x20 apart).
const PIO_IRQ: usize = 0xf000_0034;
const PIO_IRQ_FORCE: usize = 0xf000_0038;
const PIO_SM0_ADDR: usize = 0xf000_00d8;
/// The start gate: flags 4 and 5, which `wait 0 irq 4 rel` in SM0 and SM1 wait on.
const GATE: u32 = 0x30;
const PWM0: usize = 0x4009_8000;
const PWM_GLOBAL: usize = PWM0;
const PWM_CTRL0: usize = PWM0 + 0x14;
const PWM_RANGE0: usize = PWM0 + 0x18;
const PWM_DUTY0: usize = PWM0 + 0x20;
const OEOVER_DISABLE: u32 = 2 << 14;
const OEOVER: u32 = 3 << 14;
const FUNCSEL_PIO: u32 = 7;

/// Stamps per row (two words each, proc1's DSRAM). Checkpoints stop `NAMED` short of it.
const STAMPS: usize = 256;
const NAMED: usize = 48;
const CP_US: u32 = 10_000;
/// `service()` at least this often outside the timed windows.
const SERVICE_US: u32 = 400;
/// The tail after the cleanup bracket and after `final`'s window (README A3).
const TAIL_US: u32 = 26_000;
/// The fixed-count DMA end must be observed within this time from the fill start.
const FILL_US: u32 = 1_000;
const FINAL_US: u32 = 12_000;
/// Deadlines from T0 (README A4).
const REF_DEADLINE_US: u32 = 500_000;
const STIMULUS_DEADLINE_US: u32 = 1_700_000;

/// Stamp names (`verify.py` STAMPS); `CP` is a checkpoint.
const NAMES: [&str; 18] = [
    "start", "stale", "ref", "idle", "prep", "armed", "check", "s1", "s2", "s3", "s4", "s5", "s6",
    "cleanup", "stop", "fstart", "fend", "cp",
];
const START: u8 = 0;
const STALE_S: u8 = 1;
const REF: u8 = 2;
const IDLE: u8 = 3;
const PREP: u8 = 4;
const ARMED: u8 = 5;
const CHECK_S: u8 = 6;
const S1: u8 = 7;
const CLEANUP: u8 = 13;
const STOP: u8 = 14;
const FSTART: u8 = 15;
const FEND: u8 = 16;
const CP: u8 = 17;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Preflight,
    Release,
    Control,
    Final,
}
impl Kind {
    fn of(row: u32) -> Self {
        match row {
            0 => Kind::Preflight,
            r if r == ROWS - 1 => Kind::Final,
            r if r % EVERY == 0 => Kind::Control,
            _ => Kind::Release,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Kind::Preflight => "preflight",
            Kind::Release => "release",
            Kind::Control => "control",
            Kind::Final => "final",
        }
    }
}

/// Why a row stopped before its end (`RWIN_DEADLINE phase=`).
type Abandon = &'static str;

fn poke(address: usize, value: u32) {
    // SAFETY: a write of a PIO flag register; the flags written belong to the recorder.
    unsafe { (address as *mut u32).write_volatile(value) }
}

fn cvr() -> u32 {
    reg(SYST_CVR)
}
fn timer() -> u64 {
    Timer::new().now().ticks()
}

/// clk_sys cycles from the row's first read, from proc1's SysTick (fed at least every 5 ms).
struct Cycles {
    last: u32,
    total: u64,
}
impl Cycles {
    fn new() -> Self {
        Self {
            last: cvr(),
            total: 0,
        }
    }
    fn feed(&mut self, c: u32) -> u64 {
        let elapsed = if c <= self.last {
            self.last - c
        } else {
            self.last + PERIOD - c
        };
        self.total += u64::from(elapsed);
        self.last = c;
        self.total
    }
    fn at(&mut self) -> u64 {
        self.feed(cvr())
    }
}

/// One (TIMER, CVR, TIMER) reading.
#[derive(Clone, Copy)]
struct Reading {
    ta: u64,
    cvr: u32,
    tb: u64,
}

fn read_stamp() -> Reading {
    let mut r = Reading {
        ta: 0,
        cvr: 0,
        tb: u64::MAX,
    };
    for _ in 0..8 {
        let ta = timer();
        let cvr = cvr();
        let tb = timer();
        if tb - ta < r.tb - r.ta {
            r = Reading { ta, cvr, tb };
        }
        if tb - ta <= 2 {
            break;
        }
    }
    r
}

/// What one row did, for its records.
#[derive(Default)]
struct Facts {
    arms: (u32, u32),
    stale_ok: bool,
    check: Option<bool>,
    steps: [bool; 6],
    readback: [u32; 4],
    svc_request: u32,
    prep_arm: u32,
    svc_idle: u32,
    idle_phase: &'static str,
    duty0: bool,
    svc_prep: u32,
    /// `service()` calls so far at the first Armed read: more than `svc_prep` means a later
    /// call may have published PREPARED.
    svc_armed: u32,
    prep_phase: &'static str,
    armed_arm: u32,
    poll_ok: bool,
    pwm_writes: u32,
    cleanup: Option<u32>,
    preflight: [bool; 4],
    final_: [u32; 3],
}

struct Owner {
    safe: Safe<PwmOutput<0, 0, rp1_hal::pwm::Irq<1>>>,
    stamps: &'static mut [[u32; 2]; STAMPS],
    count: usize,
    last_stamp: u32,
    svc: u32,
    last_svc: u32,
    cycles: Cycles,
    row: u32,
    /// TIMER µs read before the row's first stamp: the high word of its stamps.
    row_base: u64,
    /// TIMER µs of T0's window (the deadlines' origin).
    t0: u32,
    last_arm: u32,
    /// The A_ref EN rise and the GPIO22 rise before the reference trip (row cycles).
    en_rise: Option<u64>,
    wrap: Option<u64>,
    bins: [u32; 10],
    config: [u32; 4],
    seq: u32,
    /// Set by the fallback trip: no further arm request this boot, trips repeat.
    latched: bool,
}

impl Owner {
    fn phase_name(phase: Phase) -> &'static str {
        match phase {
            Phase::Off => "off",
            Phase::Offered => "offered",
            Phase::Requested => "requested",
            Phase::Preparing => "preparing",
            Phase::Armed => "armed",
            Phase::Blocked(_) => "blocked",
            Phase::Exhausted => "exhausted",
            _ => "unknown",
        }
    }

    #[inline(never)]
    fn store(&mut self, name: u8, hi: bool, r: Reading) {
        if self.count >= STAMPS {
            return;
        }
        let dt = (r.tb - r.ta).min(63) as u32;
        let w1 = r.cvr | dt << 20 | u32::from(hi) << 26 | u32::from(name) << 27;
        self.stamps[self.count] = [r.ta as u32, w1];
        self.count += 1;
        self.last_stamp = r.ta as u32;
        self.cycles.feed(r.cvr);
    }

    #[inline(never)]
    fn stamp(&mut self, name: u8, hi: bool) {
        let r = read_stamp();
        if name != CP || self.count < STAMPS - NAMED {
            self.store(name, hi, r);
        }
    }

    fn service(&mut self) -> Phase {
        self.svc = self.svc.wrapping_add(1);
        self.last_svc = now32();
        self.safe.service()
    }

    /// The loop body of every wait: the cycle count, checkpoints, `service()` and the deadline.
    #[inline(never)]
    fn tick(&mut self) -> Result<(), Abandon> {
        self.cycles.at();
        let now = now32();
        if now.wrapping_sub(self.last_stamp) >= CP_US {
            self.stamp(CP, false);
        }
        if now.wrapping_sub(self.last_svc) >= SERVICE_US {
            self.service();
        }
        let fired = MAILBOX.fired.load(Acquire);
        if fired == self.row + 1 {
            MAILBOX.acked.store(fired, Release);
            return Err("deadline");
        }
        if MAILBOX.inhibit.load(Acquire) == 1 {
            MAILBOX.inhibit_ack.store(1, Release);
        }
        Ok(())
    }

    fn wait_cycles(&mut self, until: u64) -> Result<(), Abandon> {
        while self.cycles.at() < until {
            self.tick()?;
        }
        Ok(())
    }

    fn wait_us(&mut self, us: u32) -> Result<(), Abandon> {
        let start = now32();
        while now32().wrapping_sub(start) < us {
            self.tick()?;
        }
        Ok(())
    }

    /// Arm the row's proc0 deadline at T0 + `after_t0`, or move an armed one later without
    /// a disarmed gap. Only proc0 disarms, when it serves the cleanup.
    fn deadline(&self, after_t0: u32) -> Result<(), Abandon> {
        let at = self.t0.wrapping_add(after_t0);
        if MAILBOX.deadline_row.load(Acquire) == self.row + 1 {
            // Move, then read the TIMER once the store is complete: unless the old deadline
            // was still ahead after the move, proc0 may never have compared against it, so the
            // row is abandoned here (its expiry is never lost at the handoff).
            let old = MAILBOX.deadline_at.load(Relaxed);
            MAILBOX.deadline_at.store(at, Release);
            // SAFETY: a barrier only.
            unsafe { core::arch::asm!("dsb", options(nostack, preserves_flags)) };
            if now32().wrapping_sub(old) as i32 >= 0 {
                return Err("deadline");
            }
        } else {
            MAILBOX.deadline_at.store(at, Relaxed);
            MAILBOX.deadline_row.store(self.row + 1, Release);
        }
        Ok(())
    }

    /// The only arm request: refused after a fallback trip (`final` makes none).
    #[inline(never)]
    fn arm(&mut self) -> Result<(), Abandon> {
        if self.latched {
            return Err("latched");
        }
        self.safe.arm_local();
        Ok(())
    }

    /// Trip through the product gate from this core, before anything else on this exit, and
    /// latch: proc0 did not confirm a cleanup or answer a final request in time.
    #[inline(never)]
    fn fallback(&mut self) {
        self.safe.trip(FALLBACK_CODE);
        self.latched = true;
    }

    /// proc0's cleanup; anything but a confirmed result trips here first (`FALLBACK` set).
    #[inline(never)]
    fn cleanup(&mut self) -> u32 {
        let r = self.request(monitor::OP_CLEANUP);
        if r & monitor::CONFIRMED != 0 {
            return r;
        }
        self.fallback();
        r | FALLBACK
    }

    /// Post a proc0 request and wait for it (150 ms), serving meanwhile. No answer in time
    /// trips here first, from this core, and reads as result 0.
    #[inline(never)]
    fn request(&mut self, op: u32) -> u32 {
        self.seq += 1;
        MAILBOX.op.store(self.seq << 4 | op, Release);
        let start = now32();
        while MAILBOX.done.load(Acquire) != self.seq {
            let _ = self.tick();
            if now32().wrapping_sub(start) > 150_000 {
                self.fallback();
                return 0;
            }
        }
        MAILBOX.result.load(Relaxed)
    }

    fn drive(&mut self, duty: u32) -> bool {
        self.safe.drive_local(|| DutyTicks::new(duty)).is_ok()
    }

    /// The first offer after the last arm, within 3 s (`None`: refused, no output changed).
    #[inline(never)]
    fn offer(&mut self) -> Result<u32, &'static str> {
        let start = now32();
        loop {
            self.service();
            let s = self.safe.state();
            match s.state {
                State::Idle if s.arm > self.last_arm => return Ok(s.arm),
                State::Exhausted => return Err("exhausted"),
                _ if now32().wrapping_sub(start) > 3_000_000 => return Err("no_offer"),
                _ => {}
            }
        }
    }

    /// Steps 2 to 5 of a release or control row (README "The row engine"), from T0.
    #[inline(never)]
    fn rows_body(&mut self, kind: Kind, a_ref: u32, f: &mut Facts) -> Result<(), Abandon> {
        // 2. A_ref: armed and released unjudged; its EN rise gives the monitor's tick phase.
        self.deadline(REF_DEADLINE_US)?;
        self.arm()?;
        self.last_arm = a_ref;
        let start = now32();
        let mut en_low = false;
        loop {
            self.tick()?;
            let c = self.cycles.at();
            let en = reg(RIO_SYNC_IN) & 1 << 23 != 0;
            if en && en_low && self.en_rise.is_none() {
                self.en_rise = Some(c);
            }
            en_low |= !en;
            let s = self.safe.state();
            if s.state == State::Armed && s.arm == a_ref && self.en_rise.is_some() {
                break;
            }
            if now32().wrapping_sub(start) > 200_000 {
                return Err("armed_ref");
            }
        }
        self.stamp(STALE_S, false);
        f.stale_ok = self.drive(STALE);
        self.stamp(STALE_S, true);
        let after = self.cycles.at() + (K + 1) * FOUR_R;
        self.wait_cycles(after)?;
        // 3. The reference trip, right after a GPIO22 rise (at most three periods).
        let limit = self.cycles.at() + 3 * FOUR_R;
        let mut low = false;
        while self.cycles.at() < limit {
            let high = reg(RIO_SYNC_IN) & 1 << 22 != 0;
            if high && low {
                self.wrap = Some(self.cycles.at());
                f.poll_ok = true;
                break;
            }
            low |= !high;
            self.tick()?;
        }
        self.stamp(REF, false);
        self.safe.trip(REF_CODE);
        self.stamp(REF, true);
        f.readback = [
            reg(PWM_DUTY0),
            reg(PWM_CTRL0),
            reg(PWM_RANGE0),
            reg(PWM_GLOBAL),
        ];
        // 4. A_rel at the next offer.
        self.deadline(STIMULUS_DEADLINE_US)?;
        let a_rel = loop {
            self.tick()?;
            let s = self.safe.state();
            if s.state == State::Idle && s.arm > a_ref {
                break s.arm;
            }
        };
        f.arms = (a_ref, a_rel);
        self.last_arm = a_rel;
        self.stamp(CP, false);
        f.svc_request = self.svc;
        self.arm()?;
        let start = now32();
        let s = loop {
            let s = self.safe.state();
            if s.state == State::Preparing && s.arm == a_rel {
                break s;
            }
            self.cycles.at();
            if now32().wrapping_sub(start) > 6_000 {
                return Err("prepare");
            }
        };
        f.prep_arm = s.arm;
        self.stamp(CP, false);
        let at = self.target();
        while self.cycles.at() < at {}
        self.stamp(IDLE, false);
        f.svc_idle = self.svc + 1;
        let phase = self.service();
        let idle_after = read_stamp();
        self.store(IDLE, true, idle_after);
        f.idle_phase = Self::phase_name(phase);
        f.duty0 = reg(PWM_DUTY0) == 0;
        let at = idle_after.tb + u64::from(SETTLE_US) + 2;
        while timer() < at {
            self.cycles.at();
        }
        self.stamp(PREP, false);
        f.svc_prep = self.svc + 1;
        let phase = self.service();
        self.stamp(PREP, true);
        f.prep_phase = Self::phase_name(phase);
        // The first state() read that shows Armed, bracketed.
        let start = now32();
        loop {
            let before = read_stamp();
            let s = self.safe.state();
            let after = read_stamp();
            if s.state == State::Armed {
                self.store(ARMED, false, before);
                self.store(ARMED, true, after);
                f.armed_arm = s.arm;
                f.svc_armed = self.svc;
                break;
            }
            if !matches!(s.state, State::Preparing) || now32().wrapping_sub(start) > 80_000 {
                return Err("armed");
            }
            self.tick()?;
        }
        // Hold H periods with service only, then the stimulus.
        let hold = self.cycles.at() + H * FOUR_R;
        self.wait_cycles(hold)?;
        if kind == Kind::Release {
            self.stamp(CHECK_S, false);
            f.check = Some(self.drive(CHECK));
            self.stamp(CHECK_S, true);
            let end = self.cycles.at() + (K2 + 3) * FOUR_R;
            self.wait_cycles(end)?;
        } else {
            for (n, &(duty, periods)) in STEPS.iter().enumerate() {
                self.stamp(S1 + n as u8, false);
                f.steps[n] = self.drive(duty);
                self.stamp(S1 + n as u8, true);
                let end = self.cycles.at() + periods * FOUR_R;
                self.wait_cycles(end)?;
            }
        }
        // 5. Cleanup (proc0 disarms the deadline when it serves it), then the tail.
        self.stamp(CLEANUP, false);
        f.cleanup = Some(self.cleanup());
        self.stamp(CLEANUP, true);
        if MAILBOX.fired.load(Acquire) == self.row + 1 {
            MAILBOX.acked.store(self.row + 1, Release);
            return Err("deadline");
        }
        if f.cleanup.unwrap_or(0) & monitor::CONFIRMED == 0 {
            // No low tail to prove: stop now and abort the campaign.
            return Ok(());
        }
        self.wait_us(TAIL_US)
    }

    /// The idle call's cycle: the release predicted from A_ref's EN rise (period of the
    /// SysTicks), within the age band and φ_I in the least targeted reachable bin.
    #[inline(never)]
    fn target(&mut self) -> u64 {
        let now = self.cycles.at();
        let (Some(rise0), Some(wrap)) = (self.en_rise, self.wrap) else {
            return now + 20 * CYCLES_PER_US;
        };
        let age_lo = u64::from(SETTLE_US + 13) * CYCLES_PER_US;
        let age_hi = u64::from(BAND_HI_US - 5) * CYCLES_PER_US;
        let period = u64::from(PERIOD);
        let mut rise = rise0 + (now.saturating_sub(rise0) / period) * period;
        while rise < now + age_hi + 20 * CYCLES_PER_US {
            rise += period;
        }
        let (lo, hi) = (rise - age_hi, rise - age_lo);
        let mut order: [u32; 10] = core::array::from_fn(|b| b as u32);
        order.sort_unstable_by_key(|&b| (self.bins[b as usize], b));
        for b in order {
            let center = u64::from(b) * FOUR_R / 10 + FOUR_R / 20;
            let phase = (lo - wrap) % FOUR_R;
            let c = lo + (center + FOUR_R - phase) % FOUR_R;
            if c <= hi {
                self.bins[b as usize] += 1;
                return c;
            }
        }
        (lo + hi) / 2
    }

    fn config_now() -> [u32; 4] {
        [
            reg(TIMER_CTRL),
            reg(TIMER_CYCLES),
            reg(SYST_RVR),
            reg(SYST_CSR) & 7,
        ]
    }

    /// The time bases the verifier admits: TIMER enabled and running at 50 cycles per µs,
    /// SysTick on the processor clock with its interrupt and the frozen reload.
    fn config_admitted(&self) -> bool {
        let [ctrl, cycles, rvr, csr] = self.config;
        ctrl & 3 == 3 && cycles == 50 && rvr == 999_999 && csr == 7
    }

    fn cfg_changes(&self) -> u32 {
        let now = Self::config_now();
        let masks = [3, u32::MAX, u32::MAX, u32::MAX];
        let differ = |((a, b), m): ((&u32, &u32), &u32)| u32::from(a & m != b & m);
        now.iter().zip(&self.config).zip(&masks).map(differ).sum()
    }

    /// Print the row's stamps, serving between lines.
    #[inline(never)]
    fn print_stamps(&mut self) {
        let base = self.row_base;
        for i in 0..self.count {
            let [ta, w1] = self.stamps[i];
            let ta = base + u64::from(ta.wrapping_sub(base as u32));
            let (name, hi) = ((w1 >> 27) as usize, w1 >> 26 & 1 == 1);
            let mut o = Out::row("RWIN_S", self.row);
            o.u(" i=", i as u64);
            o.s(" name=", NAMES[name.min(CP as usize)]);
            if name != CP as usize {
                o.raw(if hi { "_hi" } else { "_lo" });
            }
            o.u(" ta=", ta);
            o.u(" cvr=", u64::from(w1 & 0xf_ffff));
            o.u(" tb=", ta + u64::from(w1 >> 20 & 63));
            o.end();
            self.service();
        }
    }
}

/// Owner's printing helpers on lease words.
#[inline(never)]
fn word(lease: &Lease<'_>, i: usize) -> u32 {
    u32::from_le_bytes(lease.as_slice()[i * 4..i * 4 + 4].try_into().unwrap())
}

#[inline(never)]
fn poison(lease: &mut Lease<'_>) {
    for chunk in lease.as_mut_slice().as_chunks_mut::<4>().0 {
        *chunk = POISON.to_le_bytes();
    }
}

/// A captured stream of the preflight: low heartbeats, then sentinels.
#[inline(never)]
fn quiet(lease: &Lease<'_>, e: usize) -> bool {
    let first = word(lease, 0) == TAG_LOW;
    let mut sentinel = false;
    for i in 0..e {
        match word(lease, i) {
            TAG_LOW if !sentinel => {}
            SENTINEL => sentinel = true,
            _ => return false,
        }
    }
    first && sentinel
}

/// SM1's capture buffer. The declared pool's slots share one size, so SM1's shorter stream gets
/// a reservation of its own instead of a second E0-sized slot.
#[repr(C, align(16))]
struct Sm1Memory([u8; E1 * 4]);
#[unsafe(link_section = ".shared")]
static mut SM1_MEMORY: Sm1Memory = Sm1Memory([0; E1 * 4]);

/// proc1's stamp store (DSRAM statics are per core).
static mut STAMP_STORE: [[u32; 2]; STAMPS] = [[0; 2]; STAMPS];

/// A setup step failed: the image runs no row.
fn setup_failed(reason: &str) -> ! {
    let mut o = Out::new("RWIN_ABORT row=0 reason=");
    o.raw(reason);
    o.end();
    loop {
        rp1_rt::wait_for_event();
    }
}

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let mut o = Out::new("RWIN_BOOT image=");
    o.raw(NAME);
    o.s(" commit=", env!("RWIN_COMMIT"));
    o.end();
    let Ok(pwm) = p.pwm0.init(clocks) else {
        setup_failed("pwm")
    };
    let Ok(safe) = p.safety.gpio12(pwm.channel0, Config::from_ticks(R)) else {
        setup_failed("safety")
    };
    let program = pio_asm!(
        "wait 0 irq 4 rel",
        "pull block",
        "mov y, osr",
        "jmp pin high",
        "low:",
        "jmp pin rise",
        "jmp x-- low",
        "mov isr, ~y",
        "push block",
        "mov x, y",
        "jmp low",
        "rise:",
        "in x, 32",
        "push block",
        "mov x, y",
        "high:",
        "jmp pin hc",
        "in x, 32",
        "push block",
        "mov x, y",
        "jmp low",
        "hc:",
        "jmp x-- high",
        "mov isr, ~null",
        "push block",
        "mov x, y",
        "jmp high",
    )
    .program;
    let Ok((pio, sms)) = p.pio.split_wait(clocks) else {
        setup_failed("pio")
    };
    let Ok(installed) = pio.install(&program) else {
        setup_failed("install")
    };
    let offset = installed.offset();
    let input_pad = PadConfig::INPUT_DEFAULT;
    let Ok((s0, rx0, mut tx0)) = PIOBuilder::from_installed_program(&installed)
        .clock_divisor_fixed_point(1, 0)
        .jmp_pin(22)
        .buffers(Buffers::RxTx)
        .pins(Pins::new().input(p.pins.gpio22, input_pad))
        .build(sms.sm0)
    else {
        setup_failed("sm0")
    };
    let Ok((s1, rx1, mut tx1)) = PIOBuilder::from_installed_program(&installed)
        .clock_divisor_fixed_point(1, 0)
        .jmp_pin(23)
        .buffers(Buffers::RxTx)
        .pins(Pins::new().input(p.pins.gpio23, input_pad))
        .build(sms.sm1)
    else {
        setup_failed("sm1")
    };
    let (mut fifo0, mut fifo1) = (rx0.into_dma(), rx1.into_dma());
    let Ok(dma) = p.dma.init(clocks) else {
        setup_failed("dma")
    };
    let (mut ch0, mut ch1) = (dma.ch0, dma.ch1);
    // SAFETY: run is entered once on proc1, and this is the only borrow of SM1_MEMORY.
    let Ok(pool1) = Pool::<1>::new(unsafe { &mut (*core::ptr::addr_of_mut!(SM1_MEMORY)).0 }) else {
        setup_failed("lease")
    };
    let (Ok(mut lease0), Ok(mut lease1)) = (p.dma_pool.lease(0, E0 * 4), pool1.lease(0, E1 * 4))
    else {
        setup_failed("lease")
    };
    let mut wait = p.wait_timer;
    let mut owner = Owner {
        safe,
        // SAFETY: the only reference to proc1's stamp store, taken once.
        stamps: unsafe { &mut *core::ptr::addr_of_mut!(STAMP_STORE) },
        count: 0,
        last_stamp: 0,
        svc: 0,
        last_svc: 0,
        cycles: Cycles::new(),
        row: 0,
        row_base: 0,
        t0: 0,
        last_arm: 0,
        en_rise: None,
        wrap: None,
        bins: [0; 10],
        config: Owner::config_now(),
        seq: 0,
        latched: false,
    };
    let c = owner.config;
    let mut o = Out::new("RWIN_CONFIG");
    for (key, value) in [
        (" R=", R),
        (" stale=", STALE),
        (" check=", CHECK),
        (" settle_us=", SETTLE_US),
        (" k=", K as u32),
        (" h=", H as u32),
        (" k2=", K2 as u32),
    ] {
        o.u(key, u64::from(value));
    }
    o.raw(" n0=");
    o.hex(N0, 8);
    o.u(" e0=", E0 as u64);
    o.u(" e1=", E1 as u64);
    o.u(" offset=", u64::from(offset));
    o.raw(" program=");
    for (i, &w) in program.code.iter().enumerate() {
        // JMP (opcode 0): the low five bits are the address.
        let w = if w >> 13 == 0 {
            (w & !0x1f) | ((w & 0x1f) + u16::from(offset))
        } else {
            w
        };
        if i > 0 {
            o.raw(",");
        }
        o.hex(u32::from(w), 4);
    }
    for (key, value) in [
        (" rows=", ROWS),
        (" tick_cycles=", c[1]),
        (" tick_ctrl=", c[0]),
        (" rvr=", c[2]),
        (" csr=", c[3]),
    ] {
        o.u(key, u64::from(value));
    }
    o.end();

    let mut sms = Some((s0, s1));
    let mut abort: Option<(u32, &str)> = None;
    let mut open = false;
    for row in 0..ROWS {
        let kind = Kind::of(row);
        owner.row = row;
        owner.count = 0;
        owner.en_rise = None;
        owner.wrap = None;
        let mut o = Out::row("RWIN_ROW", row);
        o.s(" kind=", kind.name());
        o.end();
        open = true;
        owner.cycles = Cycles::new();
        owner.last_stamp = now32();
        owner.row_base = timer();
        let mut f = Facts::default();
        // The offer (release, control) or final's inhibit and first checkpoint, before A1.
        let mut a_ref = 0;
        match kind {
            Kind::Release | Kind::Control => match owner.offer() {
                Ok(arm) => a_ref = arm,
                Err(reason) => {
                    let mut o = Out::row("RWIN_REFUSED", row);
                    o.s(" reason=", reason);
                    o.end();
                    Out::row("RWIN_ROW_END", row).end();
                    continue;
                }
            },
            Kind::Final => {
                f.final_[2] = owner.request(monitor::OP_FINAL);
                owner.stamp(FSTART, false);
                f.final_[0] = owner.request(monitor::OP_CHECK);
                owner.stamp(FSTART, true);
            }
            Kind::Preflight => {}
        }
        // A1. Start.
        poison(&mut lease0);
        poison(&mut lease1);
        let Some((mut a, mut bsm)) = sms.take() else {
            abort = Some((row, "sms"));
            break;
        };
        a.restart();
        bsm.restart();
        let (Some(cpu0), Some(cpu1)) = (fifo0.try_cpu(), fifo1.try_cpu()) else {
            abort = Some((row, "fifo"));
            break;
        };
        a.clear_fifos(cpu0, &mut tx0);
        bsm.clear_fifos(cpu1, &mut tx1);
        a.clear_rx_stall();
        bsm.clear_rx_stall();
        if !(tx0.write(N0) && tx1.write(N0)) {
            abort = Some((row, "n0"));
            break;
        }
        let (Ok(mut t0), Ok(mut t1)) = (
            ch0.try_start_from_pio(&mut fifo0, &mut lease0),
            ch1.try_start_from_pio(&mut fifo1, &mut lease1),
        ) else {
            abort = Some((row, "dma_start"));
            break;
        };
        // T0, the deadlines' origin, is read before the start bracket: never late.
        owner.t0 = now32();
        // The common start is the gate's clear, not SyncStart: both SMs run to the entry's
        // wait on their own flag (4 + n), set here after the restarts cleared them. Gate bit 1:
        // both SMs at the entry with both flags set before the clear; bit 2: both flags clear
        // and both SMs past the entry after it.
        poke(PIO_IRQ_FORCE, GATE);
        let running = (a, bsm).sync_start();
        let entry = u32::from(offset);
        let addrs = || [reg(PIO_SM0_ADDR), reg(PIO_SM0_ADDR + 0x20)];
        let held = reg(PIO_IRQ) & GATE == GATE && addrs() == [entry; 2];
        // The bracket holds only the two guard reads, the clear and its barrier: the stores
        // come after it, and proc1's exceptions are masked across it.
        // SAFETY: PRIMASK only, cleared again three statements later; nothing here waits.
        unsafe { core::arch::asm!("cpsid i", options(nostack, preserves_flags)) };
        let before = read_stamp();
        poke(PIO_IRQ, GATE);
        // SAFETY: a barrier only; the clear completes before the closing stamp.
        unsafe { core::arch::asm!("dsb", options(nostack, preserves_flags)) };
        let after = read_stamp();
        // SAFETY: re-enables what the cpsid above masked (thread mode runs unmasked).
        unsafe { core::arch::asm!("cpsie i", options(nostack, preserves_flags)) };
        owner.store(START, false, before);
        owner.store(START, true, after);
        let left = reg(PIO_IRQ) & GATE == 0 && !addrs().contains(&entry);
        let gate = u32::from(held) | u32::from(left) << 1;
        let Ok((r0, r1)) = running else {
            abort = Some((row, "sync_start"));
            break;
        };
        // The row.
        let body = match kind {
            Kind::Preflight => {
                let input = |g: usize| {
                    ctrl(g) & OEOVER == OEOVER_DISABLE
                        && ctrl(g) & 0x1f == FUNCSEL_PIO
                        && pad(g) & crate::PAD_OD != 0
                        && reg(RIO_OE) & 1 << g == 0
                };
                let start = now32();
                let mut low = true;
                while now32().wrapping_sub(start) < 200 {
                    low &= inputs_low();
                }
                f.preflight = [outputs_forced(), input(22), input(23), low];
                owner.wait_us(40_000)
            }
            Kind::Final => owner.final_body(&mut f),
            _ => owner.rows_body(kind, a_ref, &mut f),
        };
        if body.is_err() && f.cleanup.is_none() {
            f.cleanup = Some(owner.cleanup());
        }
        // A2. Stop, then the fill.
        owner.stamp(STOP, false);
        let (mut a, mut bsm) = (r0.stop(), r1.stop());
        owner.stamp(STOP, true);
        let (pc0, pc1) = (a.instruction_address(), bsm.instruction_address());
        let fdebug = reg(PIO_FDEBUG);
        a.restart();
        bsm.restart();
        // The fill needs forced-low inputs: none after an unconfirmed cleanup.
        let fill = f.cleanup.is_none_or(|c| c & monitor::CONFIRMED != 0);
        let (mut fill0, mut fill1) = (None, None);
        if fill {
            // Both TX words or neither: a half-primed fill is an error exit before any start.
            if !(tx0.write(1) & tx1.write(1)) {
                abort = Some((row, "fill_tx"));
                break;
            }
            // One deadline for both channels, from a TIMER read before the enable. A channel
            // counts only if a probe returned Ready and the TIMER read after it is below
            // FILL_US: at most FILL_US of real time whatever the tick phase.
            let start = now32();
            let Ok((r0, r1)) = (a, bsm).sync_start() else {
                abort = Some((row, "fill_start"));
                break;
            };
            loop {
                owner.cycles.at();
                let ready0 = fill0.is_none() && matches!(t0.try_complete(), Ok(Try::Ready(())));
                let ready1 = fill1.is_none() && matches!(t1.try_complete(), Ok(Try::Ready(())));
                let after = now32().wrapping_sub(start);
                if after >= FILL_US {
                    break;
                }
                if ready0 {
                    fill0 = Some(after);
                }
                if ready1 {
                    fill1 = Some(after);
                }
                if fill0.is_some() && fill1.is_some() {
                    break;
                }
            }
            sms = Some((r0.stop(), r1.stop()));
        } else {
            sms = Some((a, bsm));
        }
        let (done0, done1) = (fill0.is_some(), fill1.is_some());
        let rc0 = reclaim(t0, &mut wait);
        let rc1 = reclaim(t1, &mut wait);
        // Records.
        let cfg = owner.cfg_changes();
        if let Err(phase) = body {
            let mut o = Out::row("RWIN_DEADLINE", row);
            o.s(" phase=", phase);
            o.end();
            print_cleanup(row, f.cleanup.unwrap_or(0));
        } else {
            owner.print_stamps();
            match kind {
                Kind::Preflight => {
                    let [force, i22, i23, low] = f.preflight;
                    let ok = force
                        && owner.config_admitted()
                        && cfg == 0
                        && i22
                        && i23
                        && low
                        && fdebug & 3 == 0
                        && done0
                        && done1
                        && rc0 == "ok"
                        && rc1 == "ok"
                        && quiet(&lease0, E0)
                        && quiet(&lease1, E1);
                    let mut o = Out::row("RWIN_PREFLIGHT", row);
                    o.b(" force=", force);
                    o.b(" input22=", i22);
                    o.b(" input23=", i23);
                    o.b(" low=", low);
                    o.u(" cfg_changes=", u64::from(cfg));
                    o.b(" ok=", ok);
                    o.end();
                    if !ok {
                        abort = Some((row, "preflight"));
                    }
                }
                Kind::Final => {
                    let [s, e, ack] = f.final_;
                    let mut o = Out::row("RWIN_FINAL", row);
                    o.s(" start_state=", state_name(s));
                    o.s(" end_state=", state_name(e));
                    o.b(" start_safe=", s & monitor::SAFE != 0);
                    o.b(" end_safe=", e & monitor::SAFE != 0);
                    o.b(" inflight=", (s | e) & monitor::INFLIGHT != 0);
                    o.b(" ack=", ack & monitor::ACKED != 0);
                    o.b(" forced=", s & e & monitor::FORCED != 0);
                    o.u(" cfg_changes=", u64::from(cfg));
                    o.end();
                    // Both checkpoints answered, safe, forced, nothing in flight, Idle or
                    // Blocked; the final acknowledged; no configuration change.
                    // (State 1 or 5: the low nibble masked with 0b1011 reads 1.)
                    let settled = |r: u32| {
                        r & (monitor::SAFE | monitor::FORCED | monitor::INFLIGHT | 0xb)
                            == monitor::SAFE | monitor::FORCED | 1
                    };
                    if !(settled(s) && settled(e)) || ack & monitor::ACKED == 0 || cfg != 0 {
                        abort = Some((row, "final"));
                    }
                }
                _ => owner.print_row(kind, &f, cfg),
            }
            let mut o = Out::row("RWIN_END_CAPTURE", row);
            o.u(" pc0=", u64::from(pc0));
            o.u(" pc1=", u64::from(pc1));
            o.raw(" fdebug=");
            o.hex(fdebug, 8);
            o.b(" done0=", done0);
            o.b(" done1=", done1);
            o.u(" fill0_us=", u64::from(fill0.unwrap_or(0)));
            o.u(" fill1_us=", u64::from(fill1.unwrap_or(0)));
            o.u(" gate=", u64::from(gate));
            o.s(" reclaim0=", rc0);
            o.s(" reclaim1=", rc1);
            o.end();
            // Only a stream whose transfer returned its claims is read: a lost or cancelled
            // one prints no words (a quarantined lease is never indexed).
            for (sm, lease, e, rc) in [(0, &lease0, E0, rc0), (1, &lease1, E1, rc1)] {
                if rc != "ok" {
                    continue;
                }
                for at in (0..e).step_by(8) {
                    let mut o = Out::row("RWIN_CAP", row);
                    o.u(" sm=", sm);
                    o.u(" at=", at as u64);
                    o.raw(" words=");
                    for i in at..at + 8 {
                        if i > at {
                            o.raw(",");
                        }
                        o.hex(word(lease, i), 8);
                    }
                    o.end();
                    owner.service();
                }
            }
        }
        Out::row("RWIN_ROW_END", row).end();
        open = false;
        if f.cleanup.unwrap_or(0) & monitor::CONFIRMED == 0
            && matches!(kind, Kind::Release | Kind::Control)
        {
            abort = Some((row, "cleanup"));
        }
        if rc0 != "ok" || rc1 != "ok" {
            abort = abort.or(Some((row, "reclaim")));
        }
        if abort.is_some() {
            break;
        }
    }
    if let (true, Some((row, reason))) = (open, abort) {
        // A row left by an error exit: the same confirmed cleanup as a deadline, as an
        // abandoned row, before the abort.
        let cleanup = owner.cleanup();
        let mut o = Out::row("RWIN_DEADLINE", row);
        o.s(" phase=", reason);
        o.end();
        print_cleanup(row, cleanup);
        Out::row("RWIN_ROW_END", row).end();
    }
    match abort {
        Some((row, reason)) => {
            // The park loop trips from this core every 2 ms, whatever proc0 does with the halt
            // (an unconfirmed cleanup or unanswered request has tripped already).
            owner.latched = true;
            owner.request(monitor::OP_HALT);
            let mut o = Out::row("RWIN_ABORT", row);
            o.s(" reason=", reason);
            o.end();
        }
        None => {
            let mut o = Out::new("RWIN_END");
            o.u(" rows=", u64::from(ROWS));
            o.u(" log_errors=", u64::from(crate::out::errors()));
            o.end();
        }
    }
    loop {
        owner.service();
        if owner.latched {
            // A trip latch that changes every 2 ms keeps the monitor from offering again.
            owner.fallback();
        }
        let start = now32();
        while now32().wrapping_sub(start) < 2_000 {}
    }
}

fn state_name(r: u32) -> &'static str {
    match r & 0xf {
        1 => "idle",
        2 => "preparing",
        3 => "armed",
        4 => "exhausted",
        5 => "blocked",
        _ => "off",
    }
}

impl Owner {
    /// `final` after A1: the window, its second checkpoint and the tail.
    #[inline(never)]
    fn final_body(&mut self, f: &mut Facts) -> Result<(), Abandon> {
        self.wait_us(FINAL_US)?;
        self.stamp(FEND, false);
        f.final_[1] = self.request(monitor::OP_CHECK);
        self.stamp(FEND, true);
        self.wait_us(TAIL_US)
    }

    /// The records of a release or control row, serving between lines.
    #[inline(never)]
    fn print_row(&mut self, kind: Kind, f: &Facts, cfg: u32) {
        let row = self.row;
        let ok = |v: bool| if v { "ok" } else { "err" };
        let mut o = Out::row("RWIN_ARMS", row);
        o.u(" ref=", u64::from(f.arms.0));
        o.u(" rel=", u64::from(f.arms.1));
        o.end();
        let mut o = Out::row("RWIN_ACTIONS", row);
        o.s(" stale=", ok(f.stale_ok));
        o.s(" check=", f.check.map_or("none", ok));
        o.raw(" steps=");
        if kind == Kind::Release {
            o.raw("none");
        } else {
            for (n, &step) in f.steps.iter().enumerate() {
                if n > 0 {
                    o.raw(",");
                }
                o.raw(ok(step));
            }
        }
        o.end();
        self.service();
        let [duty, ctrl0, range, global] = f.readback;
        let mut o = Out::row("RWIN_READBACK", row);
        o.u(" duty=", u64::from(duty));
        o.b(" en=", global & 1 != 0);
        o.u(" mode=", u64::from(ctrl0 & 7));
        o.u(" range=", u64::from(range));
        // GLOBAL bit 31 is SET_UPDATE; clear means no update is pending.
        o.b(" upd_clear=", global & 1 << 31 == 0);
        o.end();
        self.service();
        let mut o = Out::row("RWIN_OWNER", row);
        for (key, value) in [
            (" pwm_writes=", f.pwm_writes),
            (" svc_request=", f.svc_request),
            (" prep_arm=", f.prep_arm),
            (" svc_idle=", f.svc_idle),
        ] {
            o.u(key, u64::from(value));
        }
        o.s(" idle_phase=", f.idle_phase);
        o.b(" duty0=", f.duty0);
        o.flush();
        self.service();
        o.u(" svc_prep=", u64::from(f.svc_prep));
        o.u(" svc_armed=", u64::from(f.svc_armed));
        o.s(" prep_phase=", f.prep_phase);
        o.u(" armed_arm=", u64::from(f.armed_arm));
        o.b(" poll_ok=", f.poll_ok);
        o.u(" cfg_changes=", u64::from(cfg));
        o.end();
        self.service();
        print_cleanup(row, f.cleanup.unwrap_or(0));
    }
}

/// Return the transfer's claims (`ok` only for a completed, retired transfer).
fn reclaim<M: rp1_hal::dma::Mode>(t: PioTransfer<'_, M>, wait: &mut WaitTimer) -> &'static str {
    match t.try_reclaim() {
        Ok(Ok(())) => "ok",
        Ok(Err(_)) => "error",
        Err(mut t) => {
            if let Ok(end) = Deadline::after(Duration::micros(1_000)) {
                let _ = t.blocking(wait).cancel_until(end);
            }
            match t.try_reclaim() {
                Ok(_) => "cancelled",
                Err(t) => {
                    // The claims stay quarantined for the firmware epoch; the campaign aborts.
                    core::mem::forget(t);
                    "lost"
                }
            }
        }
    }
}

fn print_cleanup(row: u32, r: u32) {
    let mut o = Out::row("RWIN_CLEANUP", row);
    o.b(" words_safe=", r & monitor::WORDS_SAFE != 0);
    o.b(" low=", r & monitor::LOW != 0);
    o.b(" blocked=", r & monitor::BLOCKED != 0);
    o.b(" confirmed=", r & monitor::CONFIRMED != 0);
    o.b(" fallback=", r & FALLBACK != 0);
    o.end();
}
