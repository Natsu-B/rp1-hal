//! The safety outputs on the host: the gate's code against recorded registers and the real
//! words. One test at a time (the words are one static).
extern crate std;

use super::io::{self, WORDS, Word, load, store};
use super::*;
use crate::{
    gpio,
    pwm::{DutyTicks, Output, Running},
    test_mmio::{Trace, record},
};
use embedded_hal::digital::PinState;
use rp1_proto::status::CoreState;
use std::{sync::Mutex, vec::Vec};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const EN: SafePin = SafePin {
    gpio: 6,
    funcsel: 5,
    safe_high: false,
    pad: 0x56,
};
const MOTOR: SafePin = SafePin {
    gpio: 12,
    funcsel: 0,
    safe_high: false,
    pad: 0x63,
};
static TABLE: Table = Table {
    pins: Pins {
        enable: EN,
        outputs: &[MOTOR],
    },
    period_us: 5_000,
    progress_us: 20_000,
    prepare_us: 60_000,
    monitor: 0,
};
/// 50 µs: settles in 100 µs.
const PWM_TICKS: u32 = 2_500;
type Motor = Output<0, 0, 12, Running>;

const TIMER_RAWH: usize = 0x400a_c024;
const IO_BANK0: core::ops::Range<usize> = 0x400d_0000..0x400d_4000;
const PADS_BANK0: core::ops::Range<usize> = 0x400f_0000..0x400f_4000;

fn state_address(core: usize) -> usize {
    rp1_proto::LINK_START as usize + rp1_proto::status::BLOCKS[core] + rp1_proto::status::STATE
}

/// Both cores running, the clock at `now`.
fn bench(now: u64) -> Trace {
    WORDS.clear_for_test();
    let mut trace = Trace::default();
    for core in 0..2 {
        trace
            .registers
            .insert(state_address(core), CoreState::Running.word());
    }
    set_time(&mut trace, now);
    trace
}
fn set_time(trace: &mut Trace, now: u64) {
    trace.registers.insert(TIMER_RAWH, (now >> 32) as u32);
    trace.registers.insert(crate::TIMER_RAWL, now as u32);
}
fn at(now: u64) {
    crate::test_mmio::write(TIMER_RAWH, (now >> 32) as u32);
    crate::test_mmio::write(crate::TIMER_RAWL, now as u32);
}
fn tick() {
    unsafe { __monitor_tick(&TABLE) };
}
fn pin_writes(writes: &[(usize, u32)]) -> Vec<(usize, u32)> {
    writes
        .iter()
        .copied()
        .filter(|(a, _)| IO_BANK0.contains(a) || PADS_BANK0.contains(a))
        .collect()
}
fn token() -> Token<6> {
    unsafe { Token::__new(&TABLE, 1) }
}
fn motor() -> Motor {
    Output::running_for_test(PWM_TICKS)
}

/// Monitor started on proc0 at 0, `Safe` on proc1, the first offer asked for and prepared, then
/// released: `Armed(1)` at 20 ms.
fn armed() -> Safe<Motor> {
    unsafe { io::init_watcher() };
    tick();
    let mut safe = token()
        .into_safe(unsafe { gpio::Pin::new() }, motor())
        .unwrap();
    at(5_000);
    tick();
    assert_eq!(safe.state().state, State::Idle);
    safe.arm_local();
    at(10_000);
    tick();
    assert_eq!(safe.service().state, State::Preparing);
    at(10_200);
    safe.service();
    at(15_000);
    tick();
    assert_eq!(
        safe.state(),
        SafeState {
            arm: 1,
            state: State::Armed
        }
    );
    safe
}

#[test]
fn an_arm_is_offered_prepared_released_and_driven() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        let mut safe = armed();
        assert_eq!(safe.drive_local(|| DutyTicks::new(1_000)), Ok(()));
        // A duty above the period is clipped.
        assert_eq!(safe.drive_local(|| DutyTicks::new(9_999)), Ok(()));
    });
    assert_eq!(trace.registers[&(MOTOR.ctrl() as usize)], MOTOR.run_ctrl());
    assert_eq!(trace.registers[&(EN.ctrl() as usize)], EN.run_ctrl());
    let duties: Vec<u32> = trace
        .writes
        .iter()
        .filter(|(a, _)| *a == 0x4009_8000 + 0x20)
        .map(|&(_, v)| v)
        .collect();
    // IDLE at the start and at the preparation, then the two commands.
    assert_eq!(duties, [0, 0, 1_000, PWM_TICKS]);
}

#[test]
fn nothing_is_driven_before_the_arm_this_owner_asked_for() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    record(bench(0), || {
        unsafe { io::init_watcher() };
        tick();
        let mut safe = token()
            .into_safe(unsafe { gpio::Pin::new() }, motor())
            .unwrap();
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1)),
            Err(Refused::NotArmed)
        );
        at(5_000);
        tick();
        // Offered, not asked for.
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1)),
            Err(Refused::NotArmed)
        );
        // Released for an arm this owner did not ask for.
        store(Word::Permit, 1);
        assert_eq!(safe.drive_local(|| DutyTicks::new(1)), Err(Refused::Stale));
    });
}

#[test]
fn creation_forces_enable_first_with_whole_words() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        token()
            .into_safe(unsafe { gpio::Pin::new() }, motor())
            .unwrap();
    });
    assert_eq!(
        pin_writes(&trace.writes),
        [
            (EN.ctrl() as usize, EN.safe_ctrl()),
            (EN.pad_addr() as usize, EN.safe_pad()),
            (MOTOR.ctrl() as usize, MOTOR.safe_ctrl()),
            (MOTOR.pad_addr() as usize, MOTOR.safe_pad()),
        ]
    );
    // EN's RIO level is the active one (safe low: high), set before the FORCE.
    let rio_high = trace
        .writes
        .iter()
        .position(|w| *w == (0x400e_2000, 1 << 6));
    let force = trace.writes.iter().position(|w| w.0 == EN.ctrl() as usize);
    assert!(rio_high.unwrap() < force.unwrap());
}

#[test]
fn the_release_writes_run_words_with_enable_last() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        unsafe { io::init_watcher() };
        tick();
        let mut safe = token()
            .into_safe(unsafe { gpio::Pin::new() }, motor())
            .unwrap();
        at(5_000);
        tick();
        safe.arm_local();
        at(10_000);
        tick();
        safe.service();
        at(10_200);
        safe.service();
        at(15_000);
        crate::test_mmio::write(0, 0);
        tick();
    });
    let marker = trace.writes.iter().rposition(|w| *w == (0, 0)).unwrap();
    let release = pin_writes(&trace.writes[marker..]);
    // The tick's FORCE (not yet Armed), then RUN words: outputs, EN last.
    assert_eq!(
        release[4..],
        [
            (MOTOR.ctrl() as usize, MOTOR.run_ctrl()),
            (EN.ctrl() as usize, EN.run_ctrl()),
        ]
    );
    assert!(
        trace
            .writes
            .iter()
            .all(|(a, _)| !IO_BANK0.contains(a) || a & 0x3000 == 0)
    );
}

#[test]
fn a_trip_forces_and_the_next_tick_blocks() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        let mut safe = armed();
        safe.trip();
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        at(20_000);
        tick();
        assert_eq!(
            safe.state(),
            SafeState {
                arm: 1,
                state: State::Blocked
            }
        );
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1)),
            Err(Refused::NotArmed)
        );
    });
    assert_eq!(trace.registers[&(MOTOR.ctrl() as usize)], MOTOR.safe_ctrl());
    assert_eq!(
        Reason::from_word(load(Word::TripReason)),
        Some(Reason::Latch)
    );
}

#[test]
fn the_pin_audit_ends_an_arm_whose_pins_were_forced_late() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    record(bench(0), || {
        let safe = armed();
        // A FORCE that landed after the release (design amendment D5): Armed, pins forced,
        // every report acknowledged. Only the audit leaves this state.
        crate::test_mmio::write(EN.ctrl() as usize, EN.safe_ctrl());
        at(20_000);
        tick();
        assert_eq!(safe.state().state, State::Blocked);
        assert_eq!(
            Reason::from_word(load(Word::TripReason)),
            Some(Reason::Conditions)
        );
    });
}

#[test]
fn the_pin_audit_ends_an_arm_after_a_foreign_write() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    record(bench(0), || {
        let safe = armed();
        crate::test_mmio::write(MOTOR.pad_addr() as usize, 0x80);
        at(20_000);
        tick();
        assert_eq!(safe.state().state, State::Blocked);
    });
}

#[test]
fn an_owner_without_progress_loses_the_arm() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    record(bench(0), || {
        let safe = armed();
        // The last service was at 10.2 ms; P = 20 ms.
        at(30_200);
        tick();
        assert_eq!(safe.state().state, State::Armed);
        at(30_201);
        tick();
        assert_eq!(safe.state().state, State::Blocked);
    });
}

#[test]
fn a_core_end_stores_its_state_before_the_force() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        __end(&TABLE, 1, CoreState::Panicked.word());
    });
    let state = trace
        .writes
        .iter()
        .position(|w| *w == (state_address(1), CoreState::Panicked.word()))
        .unwrap();
    let force = trace
        .writes
        .iter()
        .position(|w| w.0 == EN.ctrl() as usize)
        .unwrap();
    assert!(state < force);
}

#[test]
fn the_backstop_reports_a_stalled_monitor_once_and_forces_until_it_beats() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(bench(0), || {
        unsafe { io::init_backstop(1) };
        let tick = || unsafe { __backstop_tick(&TABLE) };
        at(19_999);
        tick();
        assert_eq!(load(Word::Latch(1)), 0);
        crate::test_mmio::write(0, 0);
        at(20_000);
        tick();
        tick();
        assert_eq!(load(Word::Latch(1)), 1);
    });
    let marker = trace.writes.iter().position(|w| *w == (0, 0)).unwrap();
    let forces = trace.writes[marker..]
        .iter()
        .filter(|w| **w == (EN.ctrl() as usize, EN.safe_ctrl()))
        .count();
    assert_eq!(forces, 2);
}

#[test]
fn outputs_never_write_io_bank0() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let trace = record(Trace::default(), || {
        let mut outputs = (
            motor(),
            unsafe { gpio::Pin::<7>::new() }.assume::<gpio::Output>(),
        );
        for command in [
            <(Motor, gpio::Pin<7, gpio::Output>)>::IDLE,
            (DutyTicks::new(100), PinState::High),
            (DutyTicks::new(u32::MAX), PinState::Low),
        ] {
            outputs.apply(command);
        }
    });
    assert!(!trace.writes.is_empty());
    assert!(pin_writes(&trace.writes).is_empty());
}

#[test]
fn an_owner_too_slow_to_prepare_is_refused() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    record(bench(0), || {
        // Settles in 2 × 20 ms: 2 × 20 + 40 + 5 + 1 = 86 ms > 60 ms.
        let slow: Motor = Output::running_for_test(1_000_000);
        let error = token().into_safe(unsafe { gpio::Pin::new() }, slow).err();
        assert_eq!(error, Some(PrepareTooShort { needed_ms: 86 }));
    });
}

/// The hook `rp1_rt::status` calls with the `safety` feature, as generated code defines it.
#[unsafe(no_mangle)]
fn __rp1_safety_end(core: u32, state: u32) {
    __end(&TABLE, core, state);
}
