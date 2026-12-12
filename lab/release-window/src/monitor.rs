//! proc0: the safety monitor (its SysTick) and, in thread mode, the row engine's deadline and
//! cleanup service. It prints nothing; the owner prints its results.
//!
//! Requests: the owner writes `op = seq << 4 | kind` (release); proc0 runs it and writes
//! `result`, then `done = seq` (release). Deadline: the owner writes `deadline_at` (TIMER µs),
//! then `deadline_row` = row + 1 (release); a later stage only moves `deadline_at` while the
//! row stays armed, and proc0 disarms (0) when it serves a cleanup. On expiry proc0 reports
//! `trip(0x5d)`, then writes `fired` = row + 1, and repeats the trip every 2 ms until it has
//! served a confirmed cleanup (the owner's `acked` only tells proc0 the owner saw the expiry).
//! An unconfirmed cleanup, an unacknowledged final or an unknown op repeats it for good.
use crate::{inputs_low, now32, outputs_forced};
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::safety::{Reporter, State};
use rp1_rt::shared;

pub const CLEANUP_CODE: u16 = 0x5c;
const DEADLINE_CODE: u16 = 0x5d;
const REPEAT_US: u32 = 2_000;
const BLOCKED_US: u32 = 100_000;

pub const OP_CLEANUP: u32 = 1;
/// `final`: publish the inhibit, trip, wait for Blocked and the owner's acknowledgement.
pub const OP_FINAL: u32 = 2;
/// `final`: read the published state and the output words.
pub const OP_CHECK: u32 = 3;
/// The campaign ended: trips every 2 ms until reset.
pub const OP_HALT: u32 = 4;

/// `OP_CLEANUP` result bits.
pub const WORDS_SAFE: u32 = 1;
pub const LOW: u32 = 2;
pub const BLOCKED: u32 = 4;
pub const CONFIRMED: u32 = 8;
/// `OP_CHECK` result: state in bits 0..3, then these.
pub const SAFE: u32 = 1 << 4;
pub const INFLIGHT: u32 = 1 << 5;
pub const FORCED: u32 = 1 << 6;
/// `OP_FINAL` result.
pub const ACKED: u32 = 1;

pub struct Mailbox {
    pub op: AtomicU32,
    pub done: AtomicU32,
    pub result: AtomicU32,
    pub deadline_at: AtomicU32,
    pub deadline_row: AtomicU32,
    pub fired: AtomicU32,
    pub acked: AtomicU32,
    pub inhibit: AtomicU32,
    pub inhibit_ack: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
pub static MAILBOX: Mailbox = Mailbox {
    op: AtomicU32::new(0),
    done: AtomicU32::new(0),
    result: AtomicU32::new(0),
    deadline_at: AtomicU32::new(0),
    deadline_row: AtomicU32::new(0),
    fired: AtomicU32::new(0),
    acked: AtomicU32::new(0),
    inhibit: AtomicU32::new(0),
    inhibit_ack: AtomicU32::new(0),
};

fn since(start: u32) -> u32 {
    now32().wrapping_sub(start)
}

pub fn run(reporter: Reporter) -> ! {
    let (mut served, mut halt, mut last_trip) = (0, false, 0u32);
    // A fired deadline stays this core's to force until a confirmed cleanup, whatever the
    // owner acknowledges.
    let mut pending = false;
    loop {
        let row = MAILBOX.deadline_row.load(Acquire);
        if row != 0 && MAILBOX.fired.load(Relaxed) != row {
            let at = MAILBOX.deadline_at.load(Relaxed);
            if now32().wrapping_sub(at) as i32 >= 0 {
                reporter.trip(DEADLINE_CODE);
                last_trip = now32();
                pending = true;
                MAILBOX.fired.store(row, Release);
            }
        }
        if (halt || pending) && since(last_trip) >= REPEAT_US {
            reporter.trip(DEADLINE_CODE);
            last_trip = now32();
        }
        let op = MAILBOX.op.load(Acquire);
        if op >> 4 == served {
            continue;
        }
        served = op >> 4;
        let result = match op & 0xf {
            OP_CLEANUP => {
                let r = cleanup(&reporter);
                // A deadline that expired before this disarm, even after the last check above,
                // is still published: the row is abandoned, never a completed one.
                let row = MAILBOX.deadline_row.load(Relaxed);
                if row != 0 && now32().wrapping_sub(MAILBOX.deadline_at.load(Relaxed)) as i32 >= 0 {
                    MAILBOX.fired.store(row, Release);
                }
                MAILBOX.deadline_row.store(0, Release);
                halt |= r & CONFIRMED == 0;
                pending &= r & CONFIRMED == 0;
                r
            }
            OP_FINAL => {
                MAILBOX.inhibit.store(1, Release);
                reporter.trip(CLEANUP_CODE);
                let blocked = wait_blocked(&reporter);
                let start = now32();
                while MAILBOX.inhibit_ack.load(Acquire) != 1 && since(start) < BLOCKED_US {
                    core::hint::spin_loop();
                }
                // Acknowledged only when the owner is inhibited, the monitor reached Blocked
                // and the outputs read forced; otherwise keep tripping.
                let acked = blocked && MAILBOX.inhibit_ack.load(Acquire) == 1 && outputs_forced();
                halt |= !acked;
                u32::from(acked)
            }
            OP_CHECK => {
                let state = reporter.state().state;
                let safe = outputs_forced();
                let inflight = matches!(state, State::Preparing | State::Armed);
                let forced = safe && MAILBOX.inhibit.load(Relaxed) == 1;
                state as u32
                    | if safe { SAFE } else { 0 }
                    | if inflight { INFLIGHT } else { 0 }
                    | if forced { FORCED } else { 0 }
            }
            _ => {
                halt = true;
                0
            }
        };
        MAILBOX.result.store(result, Relaxed);
        MAILBOX.done.store(served, Release);
    }
}

fn wait_blocked(reporter: &Reporter) -> bool {
    let start = now32();
    while reporter.state().state != State::Blocked && since(start) < BLOCKED_US {}
    reporter.state().state == State::Blocked
}

/// `trip(0x5c)`; GPIO12/13 safe words; GPIO22/23 low over 200 µs; Blocked within 100 ms.
fn cleanup(reporter: &Reporter) -> u32 {
    reporter.trip(CLEANUP_CODE);
    let words = outputs_forced();
    let (mut low, mut high) = (0u32, 0u32);
    let start = now32();
    // 201 TIMER µs: at least 200 µs of real time whatever the tick phase of `start`.
    while since(start) < 201 {
        if inputs_low() {
            low += 1;
        } else {
            high += 1;
        }
    }
    let low = high == 0 && low > 0;
    let blocked = wait_blocked(reporter);
    let mut r = 0;
    if words {
        r |= WORDS_SAFE;
    }
    if low {
        r |= LOW;
    }
    if blocked {
        r |= BLOCKED;
    }
    if words && low && blocked {
        r |= CONFIRMED;
    }
    r
}
