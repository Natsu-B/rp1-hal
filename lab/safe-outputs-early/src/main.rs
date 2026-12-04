//! S1a lab: an owner that asks for an arm before `platform::prepare`. Until prepare switches
//! clk_sys from XOSC to 200 MHz both SysTicks tick every 4S, so the monitor must offer nothing
//! and release nothing (docs/safety.md §3, "prepare の前").
//!
//! proc0 owns `Safe` (EN GPIO13, GPIO12 a RIO output); the monitor runs on proc1, launched
//! before anything else. Before prepare proc0 services `Safe`, asks for an arm and tries to
//! drive on every turn for `BEFORE_US`. Until the monitor's first tick the phase is `Off`
//! (`launch` returns when proc1 leaves reset, its SysTick starts later and ticks after 4S); from
//! then on it must be `Blocked(None)`. After `start` the same owner must reach Armed, which
//! shows that the refusal came from the clock; then it trips. One `SAFE_EARLY` line on UART0
//! (the log needs prepare); `lab/safe-outputs/verify.py --image early` judges it.
#![no_std]
#![no_main]

use rp1_hal::{
    log,
    safety::{Phase, PinState, Reason, State},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

/// At least ten of the monitor's 4S ticks (S = progress_ms / 4 = 5 ms).
const BEFORE_US: u32 = 200_000;
/// No offer came before prepare, so the first one needs no 1 s gap: Armed takes a few ticks.
const ARM_LIMIT_US: u32 = 3_000_000;
/// How long the trip may take to reach EN: 2S + M with room.
const TRIP_LIMIT_US: u32 = 100_000;
const TRIP_CODE: u16 = 0x5A;
const RIO_SYNC_IN: usize = 0x400e_0008;
const TIMER_RAWL: usize = 0x400a_c028;
const EN: u32 = 13;

/// What the turns before prepare saw.
#[derive(Default)]
struct Before {
    turns: u32,
    /// Turns whose phase was Offered, Requested, Preparing or Armed.
    offered: u32,
    /// Turns whose monitor state was Idle, Preparing or Armed.
    active: u32,
    /// Turns that saw `Off`: the monitor had not ticked yet.
    off: u32,
    /// `Off` turns after a turn that saw another phase.
    off_after: u32,
    /// µs from the start to the last `Off` turn.
    off_us: u32,
    /// Turns that were neither `Off` nor `Blocked(None)` (the clock check blocks with no record).
    other: u32,
    /// Whether the last turn saw `Blocked(None)`.
    blocked_at_end: bool,
    /// Commands applied (`drive_local` returned Ok).
    driven: u32,
    en_high: u32,
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    p.proc1.launch(&mut core).unwrap();
    let mut safe = p.safety.gpio12().unwrap();
    let before = before_prepare(&mut safe);
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let started = now_us();
    let armed = until(ARM_LIMIT_US, || {
        let phase = safe.service();
        safe.arm_local();
        phase == Phase::Armed
    });
    let to_armed_us = since(started);
    safe.trip(TRIP_CODE);
    let tripped = now_us();
    let blocked = until(TRIP_LIMIT_US, || {
        matches!(safe.service(), Phase::Blocked(Some(Reason::Latch)))
    });
    let trip_us = since(tripped);
    let en_low = u32::from(!en_high());
    log!(
        "SAFE_EARLY clk_hz={} before_us={BEFORE_US} turns={} offered={} active={} off={} off_after={} off_us={} other={} blocked_at_end={} driven={} en_high={} armed_after={} to_armed_us={to_armed_us} blocked_after_trip={} trip_us={trip_us} en_low={en_low} state={}\n",
        sys.clocks.sys().raw(),
        before.turns,
        before.offered,
        before.active,
        before.off,
        before.off_after,
        before.off_us,
        before.other,
        u32::from(before.blocked_at_end),
        before.driven,
        before.en_high,
        u32::from(armed),
        u32::from(blocked),
        safe.state().state as u32,
    )
    .ok();
    loop {
        let _ = safe.service();
    }
}

/// Every turn: service, ask for an arm, try to drive GPIO12 high.
fn before_prepare(
    safe: &mut rp1_hal::safety::Safe<rp1_hal::safety::GpioOutput<12, false>>,
) -> Before {
    let mut b = Before::default();
    let start = now_us();
    while since(start) < BEFORE_US {
        let phase = safe.service();
        safe.arm_local();
        b.driven += u32::from(safe.drive_local(|| PinState::High).is_ok());
        b.turns += 1;
        b.offered += u32::from(matches!(
            phase,
            Phase::Offered | Phase::Requested | Phase::Preparing | Phase::Armed
        ));
        b.active += u32::from(matches!(
            safe.state().state,
            State::Idle | State::Preparing | State::Armed
        ));
        if phase == Phase::Off {
            b.off += 1;
            b.off_after += u32::from(b.turns > b.off);
            b.off_us = since(start);
        } else if phase != Phase::Blocked(None) {
            b.other += 1;
        }
        b.blocked_at_end = phase == Phase::Blocked(None);
        b.en_high += u32::from(en_high());
    }
    b
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

/// Whether `done` returned true within `limit_us`.
fn until(limit_us: u32, mut done: impl FnMut() -> bool) -> bool {
    let start = now_us();
    while since(start) < limit_us {
        if done() {
            return true;
        }
    }
    false
}

/// EN's pad (RIO SYNC_IN; the gate leaves IE on).
fn en_high() -> bool {
    read(RIO_SYNC_IN) & (1 << EN) != 0
}
fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn now_us() -> u32 {
    read(TIMER_RAWL)
}
fn since(t: u32) -> u32 {
    now_us().wrapping_sub(t)
}
