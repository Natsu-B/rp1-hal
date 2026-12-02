//! proc1: the owner of the safety outputs. Its loop services the gate, asks for offers and
//! drives as proc0's mailbox says, samples the loopback pads, and runs proc0's one-shot requests.
use crate::{rp1, shared::*};
use core::sync::atomic::Ordering::Relaxed;
use rp1_hal::{
    pwm::{Config, DutyTicks, Output, Running},
    safety::{Safe, State},
};

/// 10 kHz on the 50 MHz PWM clock: 5,000 ticks, settles in 200 µs.
pub const PERIOD_TICKS: u32 = 5_000;
pub type Motor = Output<0, 0, 12, Running>;

pub fn run(clocks: &rp1_hal::clocks::Clocks, p: rp1::Proc1Resources) -> ! {
    let mut channels = p.pwm0.init(clocks).unwrap();
    channels
        .channel0
        .configure(Config::from_ticks(PERIOD_TICKS))
        .unwrap();
    let motor: Motor = channels.channel0.output(p.pins.gpio12).enable().unwrap();
    let mut safe = p.safety.into_safe(p.pins.gpio13, motor).unwrap();
    let mut served = MAILBOX.request.load(Relaxed) >> 8;
    let mut trip_due: Option<u32> = None;
    loop {
        MAILBOX.observer.sample();
        let state = safe.service();
        let mode = MAILBOX.mode.load(Relaxed);
        if mode != QUIET && state.state == State::Idle {
            safe.arm_local();
            let after = MAILBOX.trip_after_us.load(Relaxed);
            if after != 0 {
                trip_due = Some(now_us().wrapping_add(after));
            }
        }
        if let Some(due) = trip_due
            && now_us().wrapping_sub(due) < 1 << 31
        {
            trip_due = None;
            trip(&safe);
        }
        if mode == ARM_DRIVE {
            let duty = MAILBOX.duty.load(Relaxed);
            let _ = safe.drive_local(|| DutyTicks::new(duty));
        }
        let request = MAILBOX.request.load(Relaxed);
        if request >> 8 != served {
            served = request >> 8;
            let op = request & 0xff;
            if op == OP_WATCH_MONITOR_END {
                MAILBOX.stall_began.store(0, Relaxed);
            }
            rp1_proto::barrier();
            MAILBOX.done.store(served, Relaxed);
            if op == OP_WATCH_MONITOR_END {
                monitor_ended(&mut safe);
            }
            one_shot(&safe, op);
        }
    }
}

fn trip(safe: &Safe<Motor>) {
    MAILBOX.trip_at.store(now_us(), Relaxed);
    safe.trip();
}

fn one_shot(safe: &Safe<Motor>, op: u32) {
    match op {
        OP_TRIP => trip(safe),
        OP_STALL => {
            MAILBOX.stall_began.store(now_us(), Relaxed);
            stall(MAILBOX.duty.load(Relaxed));
            MAILBOX.stall_ended.store(now_us(), Relaxed);
        }
        OP_FORCE_CYCLES => {
            let shared = force_cycles(force_in_shared_sram);
            let isram = force_cycles(force_in_isram);
            for (word, value) in FORCE_CYCLES
                .0
                .iter()
                .zip([shared.0, shared.1, isram.0, isram.1])
            {
                word.store(value, Relaxed);
            }
        }
        OP_PANIC => end_with_panic(),
        OP_FAULT => end_with_fault(),
        _ => {}
    }
}

/// (min, max) cycles of 1,000 FORCEs, each under PRIMASK, timed by this core's SysTick (the
/// backstop's, running).
fn force_cycles(force: fn()) -> (u32, u32) {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..1_000 {
        let cycles = rp1_rt::interrupt::__primask_free(|| {
            let began = rp1_hal::safety::lab::stamp();
            force();
            rp1_hal::safety::lab::elapsed(began, rp1_hal::safety::lab::stamp())
        });
        min = min.min(cycles);
        max = max.max(cycles);
    }
    (min, max)
}

#[inline(never)]
fn force_in_shared_sram() {
    rp1_hal::safety::lab::force(&rp1::safety::TABLE);
}
#[rp1_rt::isram]
fn force_in_isram() {
    rp1_hal::safety::lab::force(&rp1::safety::TABLE);
}

/// proc0 ends (panic or fault) after acknowledging: watch EN fall, then log from this core.
fn monitor_ended(safe: &mut Safe<Motor>) -> ! {
    while MAILBOX.stall_began.load(Relaxed) == 0 {
        MAILBOX.observer.sample();
        safe.service();
    }
    let began = MAILBOX.stall_began.load(Relaxed);
    while since(began) < 200_000 {
        MAILBOX.observer.sample();
        safe.service();
    }
    let fell = MAILBOX.observer.fell.load(Relaxed).wrapping_sub(began);
    rp1_hal::log!(
        "SAFE_END_RESULT kind={} end_to_en_low_us={fell} en_high_now={} state={}\n",
        if cfg!(feature = "end-monitor-panic") {
            "monitor_panic"
        } else {
            "monitor_fault"
        },
        MAILBOX.observer.en_high.load(Relaxed),
        safe.state().state as u32
    )
    .ok();
    loop {
        MAILBOX.observer.sample();
    }
}

pub fn end_with_panic() -> ! {
    MAILBOX.stall_began.store(now_us(), Relaxed);
    panic!("safe-outputs: terminal stimulus");
}

pub fn end_with_fault() -> ! {
    MAILBOX.stall_began.store(now_us(), Relaxed);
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
