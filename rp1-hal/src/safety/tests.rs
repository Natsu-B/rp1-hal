//! The safety outputs on the host: the gate's code against recorded registers and the real
//! words. One test at a time (the words are one static).
extern crate std;

use super::io::{self, Seen, WORDS, Word, load, store};
use super::*;
use crate::{
    pwm::{self, Config, DutyTicks},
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
const LAMP: SafePin = SafePin {
    gpio: 7,
    funcsel: 5,
    safe_high: true,
    pad: 0x56,
};
static OUTPUTS: [SafePin; 1] = [MOTOR];
static TABLE: Table = unsafe {
    Table::__new(
        Pins {
            enable: EN,
            outputs: &OUTPUTS,
        },
        5_000,
        20_000,
        60_000,
        1,
        false,
    )
};
static TWO: [SafePin; 2] = [MOTOR, LAMP];
static TABLE_TWO: Table = unsafe {
    Table::__new(
        Pins {
            enable: EN,
            outputs: &TWO,
        },
        5_000,
        20_000,
        60_000,
        1,
        true,
    )
};
/// 50 µs: settles in 100 µs.
const PWM_TICKS: u32 = 2_500;
type Motor = PwmOutput<0, 0>;
type Lamp = GpioOutput<7, true>;

const TIMER_RAWH: usize = 0x400a_c024;
const IO_BANK0: core::ops::Range<usize> = 0x400d_0000..0x400d_4000;
const PADS_BANK0: core::ops::Range<usize> = 0x400f_0000..0x400f_4000;
const RIO: core::ops::Range<usize> = 0x400e_0000..0x400e_4000;
const PWM0: core::ops::Range<usize> = 0x4009_8000..0x4009_c000;
const RIO_OUT: usize = 0x400e_0000;
const RIO_OE: usize = 0x400e_0004;
const DUTY0: usize = 0x4009_8000 + 0x20;
const GLOBAL_CTRL0: usize = 0x4009_8000;
const RESETS_DONE1: usize = 0x4001_401c;

/// Both cores running, the clock at `now`, IO_BANK0 and PWM0 out of reset, clk_sys at 200 MHz.
fn bench(now: u64) -> Trace {
    let mut trace = bench_before_prepare(now);
    trace
        .registers
        .extend(crate::clocks::sys_registers_for_test(true));
    trace
}
/// [`bench`] with clk_sys still on XOSC, as before `platform::prepare`.
fn bench_before_prepare(now: u64) -> Trace {
    WORDS.clear_for_test();
    for core in 0..2 {
        unsafe { rp1_rt::status::__state_word(core) }.store(CoreState::Running.word(), Relaxed);
    }
    let mut trace = Trace::default();
    trace.registers.insert(RESETS_DONE1, 1 << 19 | 1 << 4);
    trace
        .registers
        .extend(crate::clocks::sys_registers_for_test(false));
    set_time(&mut trace, now);
    trace
}
/// Move clk_sys to PLL_SYS (`switched`) or back to XOSC.
fn switch_clk_sys(switched: bool) {
    for (address, value) in crate::clocks::sys_registers_for_test(switched) {
        crate::test_mmio::write(address, value);
    }
}
use core::sync::atomic::Ordering::Relaxed;
fn set_time(trace: &mut Trace, now: u64) {
    trace.registers.insert(TIMER_RAWH, (now >> 32) as u32);
    trace.registers.insert(crate::TIMER_RAWL, now as u32);
}
fn at(now: u64) {
    crate::test_mmio::write(TIMER_RAWH, (now >> 32) as u32);
    crate::test_mmio::write(crate::TIMER_RAWL, now as u32);
}
fn tick_of(table: &'static Table) {
    #[cfg(feature = "test-hooks")]
    if probed::ON.get() {
        return probed::tick(table);
    }
    unsafe { __monitor_tick::<0>(table) };
}
fn tick() {
    tick_of(&TABLE);
}
fn pin_writes(writes: &[(usize, u32)]) -> Vec<(usize, u32)> {
    writes
        .iter()
        .copied()
        .filter(|(a, _)| IO_BANK0.contains(a) || PADS_BANK0.contains(a))
        .collect()
}
/// What the generated `p.safety.gpio12(channel0, config)` does.
fn create(table: &'static Table, ticks: u32) -> Result<Safe<Motor>, SetupError> {
    create_as(table, ticks)
}
fn create_as<A: Arming>(table: &'static Table, ticks: u32) -> Result<Safe<Motor, A>, SetupError> {
    let channels = pwm::start_for_test();
    let setup = unsafe { Token::__new(table).__force() }?;
    let motor = unsafe { setup.__pwm(channels.channel0, Config::from_ticks(ticks)) }?;
    Ok(unsafe { setup.__finish(motor) })
}
fn safe() -> Safe<Motor> {
    create(&TABLE, PWM_TICKS).unwrap()
}

/// Monitor started on proc0 at 0, `Safe` on proc1, the first offer asked for and prepared, then
/// released: `Armed(1)` at 15 ms.
fn armed() -> Safe<Motor> {
    unsafe { io::init_monitor() };
    tick();
    let mut safe = safe();
    at(5_000);
    tick();
    assert_eq!(safe.service(), Phase::Offered);
    safe.arm_local();
    assert_eq!(safe.service(), Phase::Requested);
    at(10_000);
    tick();
    assert_eq!(safe.service(), Phase::Preparing);
    at(10_200);
    safe.service();
    at(15_000);
    tick();
    assert_eq!(safe.service(), Phase::Armed);
    safe
}

#[test]
fn an_arm_is_offered_prepared_released_and_driven() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        let mut safe = armed();
        assert_eq!(safe.drive_local(|| DutyTicks::new(1_000)), Ok(()));
        // A duty above the period is clipped.
        assert_eq!(safe.drive_local(|| DutyTicks::new(9_999)), Ok(()));
        core::mem::forget(safe);
    });
    assert_eq!(trace.registers[&(MOTOR.ctrl() as usize)], MOTOR.run_ctrl());
    assert_eq!(trace.registers[&(EN.ctrl() as usize)], EN.run_ctrl());
    let duties: Vec<u32> = trace
        .writes
        .iter()
        .filter(|(a, _)| *a == DUTY0)
        .map(|&(_, v)| v)
        .collect();
    // The block's start, IDLE at the output's start and at the preparation, then the two
    // commands.
    assert_eq!(duties, [0, 0, 0, 1_000, PWM_TICKS]);
}

#[test]
fn nothing_is_driven_before_the_arm_this_owner_asked_for() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        unsafe { io::init_monitor() };
        tick();
        let mut safe = safe();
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
        core::mem::forget(safe);
    });
}

/// Design §5.5 with decision D: FORCE first, every store read back and the SAFE words checked,
/// then EN's RIO (read back), then the output from IDLE to running; the pins' registers are
/// written by the FORCE only.
#[test]
fn creation_forces_and_checks_every_pin_before_enable_and_outputs() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut b = bench(0);
    // EN left on RIO without override (a previous owner): its RIO must not move first.
    b.registers.insert(EN.ctrl() as usize, 5);
    let trace = record(b, || core::mem::forget(safe()));
    assert_eq!(
        pin_writes(&trace.writes),
        [
            (EN.ctrl() as usize, EN.safe_ctrl()),
            (EN.pad_addr() as usize, EN.safe_pad()),
            (MOTOR.ctrl() as usize, MOTOR.safe_ctrl()),
            (MOTOR.pad_addr() as usize, MOTOR.safe_pad()),
        ]
    );
    let position = |w: (usize, u32)| trace.writes.iter().position(|x| *x == w).unwrap();
    let force = position((EN.ctrl() as usize, EN.safe_ctrl()));
    let first_rio = trace
        .writes
        .iter()
        .position(|w| RIO.contains(&w.0))
        .unwrap();
    assert!(force < first_rio);
    // EN active (safe low: high) at RIO OUT, then OE.
    assert!(position((RIO_OUT + 0x2000, 1 << 6)) < position((RIO_OE + 0x2000, 1 << 6)));
    // The output's IDLE (DUTY 0 after the block's start) before the channel is on.
    let block_started = trace
        .writes
        .iter()
        .rposition(|w| w.0 == 0x4009_8000 + 0x3000)
        .unwrap();
    let idle = block_started
        + trace.writes[block_started..]
            .iter()
            .position(|w| *w == (DUTY0, 0))
            .unwrap();
    assert!(idle < position((GLOBAL_CTRL0 + 0x2000, 1)));
    every_store_is_read_back(&trace, force);
}

/// From `from` on, every store to a pin, RIO or PWM register is followed by a
/// read of the same register before the next store.
fn every_store_is_read_back(trace: &Trace, from: usize) {
    let watched = |a: usize| {
        IO_BANK0.contains(&a) || PADS_BANK0.contains(&a) || RIO.contains(&a) || PWM0.contains(&a)
    };
    let mut events: Vec<(usize, bool, usize)> = Vec::new();
    for (i, &(a, _)) in trace.writes.iter().enumerate().skip(from) {
        if watched(a) {
            events.push((trace.write_order[i], true, a & !0x3000));
        }
    }
    for (i, &(a, _)) in trace.reads.iter().enumerate() {
        if watched(a) {
            events.push((trace.read_order[i], false, a));
        }
    }
    events.sort();
    for (i, &(_, write, address)) in events.iter().enumerate() {
        if write {
            assert!(
                events
                    .get(i + 1)
                    .is_some_and(|&(_, w, a)| !w && a == address),
                "store to {address:#x} not read back"
            );
        }
    }
}

#[test]
fn a_pin_that_does_not_read_back_stops_the_creation() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut b = bench(0);
    b.read_masks.insert(MOTOR.pad_addr() as usize, !1);
    let trace = record(b, || {
        let error = create(&TABLE, PWM_TICKS).err();
        assert_eq!(
            error,
            Some(SetupError::PinAudit(PinMismatch {
                gpio: 12,
                register: PinRegister::Pad
            }))
        );
    });
    // Nothing after the FORCE: EN's RIO and the channel stay untouched.
    assert!(!trace.writes.iter().any(|w| RIO.contains(&w.0)));
    assert!(!trace.writes.contains(&(GLOBAL_CTRL0 + 0x2000, 1)));
}

#[test]
fn the_release_writes_run_words_with_enable_last() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        unsafe { io::init_monitor() };
        tick();
        let mut safe = safe();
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
        core::mem::forget(safe);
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
    every_store_is_read_back(&trace, marker);
}

#[test]
fn a_trip_forces_and_the_next_tick_blocks_with_its_code() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        let mut safe = armed();
        safe.trip(42);
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        at(20_000);
        tick();
        assert_eq!(safe.service(), Phase::Blocked(Some(Reason::Latch)));
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1)),
            Err(Refused::Tripped(Some(Reason::Latch)))
        );
        let trip = safe.last_trip().unwrap();
        assert_eq!((trip.arm, trip.at_us), (1, 20_000));
        assert_eq!(trip.code, Some(TripCode { core: 1, code: 42 }));
        assert_eq!(trip.pin, None);
        core::mem::forget(safe);
    });
    assert_eq!(trace.registers[&(MOTOR.ctrl() as usize)], MOTOR.safe_ctrl());
}

#[test]
fn a_stall_report_of_the_backstop_carries_no_code() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let safe = armed();
        // An earlier code of this core, then a report without one.
        safe.trip(7);
        store(Word::Latch(1), load(Word::Latch(1)) + 1);
        at(20_000);
        tick();
        assert_eq!(safe.last_trip().unwrap().code, None);
        core::mem::forget(safe);
    });
}

#[test]
fn the_pin_audit_ends_an_arm_whose_pins_were_forced_late() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let mut safe = armed();
        // A FORCE that landed after the release: Armed, pins forced,
        // every report acknowledged. Only the audit leaves this state.
        crate::test_mmio::write(EN.ctrl() as usize, EN.safe_ctrl());
        at(20_000);
        tick();
        assert_eq!(safe.service(), Phase::Blocked(Some(Reason::PinAudit)));
        let mismatch = PinMismatch {
            gpio: 6,
            register: PinRegister::Ctrl,
        };
        assert_eq!(safe.last_trip().unwrap().pin, Some(mismatch));
        core::mem::forget(safe);
    });
}

#[test]
fn the_pin_audit_records_the_first_changed_pin_and_register() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let safe = armed();
        crate::test_mmio::write(MOTOR.pad_addr() as usize, 0x80);
        at(20_000);
        tick();
        let trip = safe.last_trip().unwrap();
        assert_eq!(trip.reason, Some(Reason::PinAudit));
        let mismatch = PinMismatch {
            gpio: 12,
            register: PinRegister::Pad,
        };
        assert_eq!(trip.pin, Some(mismatch));
        core::mem::forget(safe);
    });
}

/// Both SysTicks run before `platform::prepare` with a reload for 200 MHz while clk_sys is still
/// XOSC: their period is 4S. The monitor forces every tick but offers nothing, and an arm asked
/// for by hand is not released, until clk_sys is PLL_SYS.
#[test]
fn no_arm_is_offered_or_released_before_clk_sys_is_final() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench_before_prepare(0), || {
        unsafe { io::init_monitor() };
        tick();
        let mut safe = safe();
        for (n, now) in [20_000, 40_000, 60_000, 80_000].into_iter().enumerate() {
            at(now);
            tick();
            assert_eq!(safe.service(), Phase::Blocked(None), "tick {n}");
            safe.arm_local();
            // An owner that wrote the word anyway.
            store(Word::LocalArm, safe.state().arm + 1);
            store(Word::Prepared, safe.state().arm + 1);
        }
        assert_eq!(load(Word::Permit), 0);
        switch_clk_sys(true);
        at(100_000);
        tick();
        assert_eq!(safe.service(), Phase::Offered);
        core::mem::forget(safe);
    });
    let en_run = (EN.ctrl() as usize, EN.run_ctrl());
    assert!(!trace.writes.contains(&en_run));
    // The creation's FORCE and every one of the six ticks'.
    let forced = trace
        .writes
        .iter()
        .filter(|&&w| w == (EN.ctrl() as usize, EN.safe_ctrl()))
        .count();
    assert_eq!(forced, 7);
}

#[test]
fn an_owner_before_the_monitors_first_tick_sees_off_and_can_do_nothing() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench_before_prepare(0), || {
        unsafe { io::init_monitor() };
        let mut safe = safe();
        assert_eq!(safe.service(), Phase::Off);
        safe.arm_local();
        assert_eq!(load(Word::LocalArm), 0);
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1_000)),
            Err(Refused::NotArmed)
        );
        at(20_000);
        tick();
        assert_eq!(safe.service(), Phase::Blocked(None));
        core::mem::forget(safe);
    });
    assert!(!trace.writes.contains(&(EN.ctrl() as usize, EN.run_ctrl())));
    // The creation forced EN before the owner could see any phase; the command never landed.
    assert!(trace.writes.contains(&(EN.ctrl() as usize, EN.safe_ctrl())));
    assert!(!trace.writes.contains(&(DUTY0, 1_000)));
}

#[test]
fn an_arm_ends_when_clk_sys_leaves_its_final_clock() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        let mut safe = armed();
        switch_clk_sys(false);
        at(20_000);
        tick();
        assert_eq!(safe.service(), Phase::Blocked(Some(Reason::Clock)));
        assert_eq!(safe.last_trip().unwrap().pin, None);
        core::mem::forget(safe);
    });
    assert_eq!(
        trace.registers[&(EN.ctrl() as usize)],
        EN.safe_ctrl(),
        "EN forced"
    );
}

#[test]
fn an_owner_without_progress_loses_the_arm() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let safe = armed();
        // The last service follows the 15 ms tick; the monitor sees it change at 20 ms, and
        // P = 20 ms.
        at(20_000);
        tick();
        at(40_000);
        tick();
        assert_eq!(safe.state().state, State::Armed);
        at(40_001);
        tick();
        assert_eq!(safe.state().state, State::Blocked);
        assert_eq!(safe.last_trip().unwrap().reason, Some(Reason::Conditions));
        core::mem::forget(safe);
    });
}

/// A beat stored after the monitor's snapshot of it and before its time read
/// counts at the next tick and never as a stale beat (the old check took `now - beat` with
/// the beat one µs newer than `now`).
#[test]
fn a_beat_between_the_monitors_two_reads_is_not_stale() {
    let mut seen = Seen::new(1_000);
    // The snapshot is the old beat 0; the owner beats (1) before `now` is read.
    assert!(seen.progressing(0, 1_000, 20_000));
    assert!(seen.progressing(0, 21_000, 20_000));
    assert!(seen.progressing(1, 21_001, 20_000));
    assert!(seen.progressing(1, 41_001, 20_000));
    assert!(!seen.progressing(1, 41_002, 20_000));
}

/// The time the monitor last saw a change is 64 bits; across the carry of the low
/// word and after a stall longer than 2^32 µs, the deadline still holds.
#[test]
fn the_progress_deadline_holds_across_the_timers_carry() {
    let near = (1u64 << 32) - 10;
    let mut seen = Seen::new(near);
    assert!(seen.progressing(5, near, 20_000));
    assert!(seen.progressing(5, near + 20_000, 20_000));
    assert!(!seen.progressing(5, near + 20_001, 20_000));
    // The same beat 2^32 µs later is not a fresh beat.
    assert!(!seen.progressing(5, near + (1 << 32), 20_000));
    assert!(seen.progressing(6, near + (1 << 32) + 1, 20_000));
}

#[test]
fn a_beat_between_the_reads_keeps_an_armed_owner_armed() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let mut safe = armed();
        // The owner beats at the µs of the monitor's tick, every 5 ms.
        for t in [20_000, 25_000, 30_000, 35_000, 40_000] {
            at(t);
            safe.service();
            tick();
            assert_eq!(safe.state().state, State::Armed);
        }
        core::mem::forget(safe);
    });
}

#[test]
fn a_declared_thread_beat_is_a_progress_source() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        unsafe { io::init_monitor() };
        tick_of(&TABLE_TWO);
        let channels = pwm::start_for_test();
        let setup = unsafe { Token::__new(&TABLE_TWO).__force() }.unwrap();
        let motor = unsafe { setup.__pwm(channels.channel0, Config::from_ticks(PWM_TICKS)) };
        let lamp: Lamp = unsafe { setup.__gpio() }.unwrap();
        let mut safe = unsafe { setup.__finish((motor.unwrap(), lamp)) };
        let thread = unsafe { ThreadBeat::__new() };
        thread.beat();
        let mut t = 0;
        let mut step = |safe: &mut Safe<(Motor, Lamp)>, thread_beats: bool| {
            t += 5_000;
            at(t);
            safe.service();
            if thread_beats {
                thread.beat();
            }
            if safe.service() == Phase::Offered {
                safe.arm_local();
            }
            tick_of(&TABLE_TWO);
        };
        for _ in 0..4 {
            step(&mut safe, true);
        }
        assert_eq!(safe.state().state, State::Armed);
        // The interrupt keeps serving; the thread stops.
        for _ in 0..5 {
            step(&mut safe, false);
        }
        assert_eq!(safe.state().state, State::Blocked);
        assert_eq!(safe.last_trip().unwrap().reason, Some(Reason::Conditions));
        // IDLE of a GPIO output is its safe level.
        assert_eq!(crate::read(RIO_OUT) & 1 << 7, 1 << 7);
        core::mem::forget(safe);
    });
}

#[test]
fn a_core_end_stores_its_state_in_the_status_word_and_forces() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        unsafe { __end(&TABLE, 1, CoreState::Panicked.word()) };
        assert_eq!(
            unsafe { rp1_rt::status::__state_word(1) }.load(Relaxed),
            CoreState::Panicked.word()
        );
        // The FORCE saw the state already stored: it was in place at the first pin write.
    });
    assert_eq!(
        pin_writes(&trace.writes)[0],
        (EN.ctrl() as usize, EN.safe_ctrl())
    );
}

#[test]
fn the_backstop_reports_a_stalled_monitor_once_and_forces_until_it_beats() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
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
fn outputs_never_write_io_bank0_and_read_back_every_store() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        let _channels = pwm::start_for_test();
        crate::test_mmio::write(0, 0);
        let motor: Motor = PwmOutput::start(Config::from_ticks(PWM_TICKS)).unwrap();
        let lamp: Lamp = GpioOutput::start().unwrap();
        let mut outputs = (motor, lamp);
        for command in [
            <(Motor, Lamp)>::IDLE,
            (DutyTicks::new(100), PinState::Low),
            (DutyTicks::new(u32::MAX), PinState::High),
        ] {
            outputs.__apply(command, &mut |error| panic!("{error:?}"));
        }
    });
    let marker = trace.writes.iter().position(|w| *w == (0, 0)).unwrap();
    assert!(trace.writes.len() > marker + 4);
    assert!(pin_writes(&trace.writes[marker..]).is_empty());
    every_store_is_read_back(&trace, marker + 1);
}

/// The FORCE comes first, so a refused output leaves EN forced; the channel
/// never starts.
#[test]
fn an_output_too_slow_to_prepare_is_refused_after_the_force() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        // Settles in 2 × 20 ms: 2 × 20 + 40 + 5 + 1 = 86 ms > 60 ms.
        let error = create(&TABLE, 1_000_000).err();
        assert_eq!(error, Some(SetupError::PrepareTooShort { needed_ms: 86 }));
    });
    assert_eq!(
        pin_writes(&trace.writes)[0],
        (EN.ctrl() as usize, EN.safe_ctrl())
    );
    assert!(!trace.writes.contains(&(GLOBAL_CTRL0 + 0x2000, 1)));
}

/// Dropping a `Safe` trips; forgetting it is collected by the progress deadline.
#[test]
fn a_dropped_safe_trips_and_a_forgotten_one_loses_its_arm_at_the_deadline() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let safe = armed();
        drop(safe);
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        at(20_000);
        tick();
        let trip = read_trip().unwrap();
        assert_eq!(trip.reason, Some(Reason::Latch));
        assert_eq!(
            trip.code,
            Some(TripCode {
                core: 1,
                code: TripCode::DROPPED
            })
        );
    });
    record(bench(0), || {
        core::mem::forget(armed());
        at(20_000);
        tick();
        at(40_000);
        tick();
        assert_eq!(published_state().state, State::Armed);
        at(40_001);
        tick();
        assert_eq!(published_state().state, State::Blocked);
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
    });
}

#[test]
fn an_output_store_that_does_not_read_back_trips() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let mut safe = armed();
        crate::test_mmio::set(DUTY0, 0);
        crate::test_mmio::with_read_mask(DUTY0, 0xff);
        assert_eq!(
            safe.drive_local(|| DutyTicks::new(1_000)),
            Err(Refused::ReadBack(ReadBack { address: DUTY0 }))
        );
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        at(20_000);
        tick();
        let trip = safe.last_trip().unwrap();
        assert_eq!(
            trip.code,
            Some(TripCode {
                core: 1,
                code: TripCode::READ_BACK
            })
        );
        core::mem::forget(safe);
    });
}

/// `GPIO 12 PWM, GPIO 7 high-safe GPIO` released, driving; the thread beats as well.
fn armed_two() -> Safe<(Motor, Lamp)> {
    unsafe { io::init_monitor() };
    tick_of(&TABLE_TWO);
    let channels = pwm::start_for_test();
    let setup = unsafe { Token::__new(&TABLE_TWO).__force() }.unwrap();
    let motor = unsafe { setup.__pwm(channels.channel0, Config::from_ticks(PWM_TICKS)) }.unwrap();
    let lamp: Lamp = unsafe { setup.__gpio() }.unwrap();
    let mut safe = unsafe { setup.__finish((motor, lamp)) };
    let thread = unsafe { ThreadBeat::__new() };
    for t in 1..=4 {
        at(t * 5_000);
        thread.beat();
        if safe.service() == Phase::Offered {
            safe.arm_local();
        }
        tick_of(&TABLE_TWO);
    }
    assert_eq!(safe.service(), Phase::Armed);
    safe
}

#[test]
fn a_store_that_does_not_read_back_forces_before_the_later_outputs_and_is_returned() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut driven = 0;
    let trace = record(bench(0), || {
        let mut safe = armed_two();
        crate::test_mmio::set(DUTY0, 0);
        crate::test_mmio::with_read_mask(DUTY0, 0xff);
        driven = crate::test_mmio::writes_len();
        let result = safe.drive_local(|| (DutyTicks::new(1_000), PinState::Low));
        assert_eq!(result, Err(Refused::ReadBack(ReadBack { address: DUTY0 })));
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        assert_eq!(crate::read(LAMP.ctrl() as usize), LAMP.safe_ctrl());
        // The GPIO output after the failed PWM store took its command all the same.
        assert_eq!(crate::read(RIO_OUT) & 1 << 7, 0);
        core::mem::forget(safe);
    });
    // In the order of the outputs: the PWM store, the FORCE, then the GPIO output's store.
    let after = &trace.writes[driven..];
    let position = |w: (usize, u32)| after.iter().position(|x| *x == w).unwrap();
    let duty = position((DUTY0, 1_000));
    let force = position((EN.ctrl() as usize, EN.safe_ctrl()));
    let lamp = position((RIO_OUT + 0x3000, 1 << 7));
    assert!(duty < force && force < lamp, "{after:x?}");
}

/// A trip from an interrupt of the same core between the thread's code and its latch: both
/// reports count, and the code word belongs to the latest.
#[test]
fn a_report_from_an_interrupt_inside_a_report_keeps_code_and_latch_together() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let safe = armed();
        let thread = unsafe { Reporter::__new(&TABLE, 0) };
        let interrupt = thread;
        io::interrupt::pend_after(Word::Code(0), move || interrupt.trip(9));
        thread.trip(42);
        assert_eq!(load(Word::Latch(0)), 2);
        assert_eq!(load(Word::Code(0)) >> 16, 2);
        at(20_000);
        tick();
        assert_eq!(
            safe.last_trip().unwrap().code,
            Some(TripCode { core: 0, code: 9 })
        );
        core::mem::forget(safe);
    });
}

/// The slot of design §5.2 holds a `Safe` for the interrupts of its core.
#[test]
fn a_safe_moves_into_a_slot_of_its_core() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // On a host every call is core 0 (another core's slot is a debug assertion there).
    static SLOT: SafeSlot<Motor, 0> = SafeSlot::new();
    record(bench(0), || {
        let safe = armed();
        assert!(SLOT.put(safe).is_ok());
        assert_eq!(SLOT.try_with(|safe| safe.service()), Some(Phase::Armed));
        // A full slot gives the second `Safe` back.
        let second = unsafe { Setup::new_for_test(&TABLE).__finish(()) };
        let other: SafeSlot<(), 0> = SafeSlot::new();
        assert!(other.put(second).is_ok());
        let third = unsafe { Setup::new_for_test(&TABLE).__finish(()) };
        let third = other.put(third).unwrap_err();
        core::mem::forget(third);
        core::mem::forget(other);
    });
}

/// The hook `rp1_rt::status` calls with the `safety` feature, as generated code defines it.
#[unsafe(no_mangle)]
fn __rp1_safety_end(core: u32, state: u32) {
    unsafe { __end(&TABLE, core, state) };
}

/// The lab's seam (`test-hooks`): the probed tick does what the tick does, and the probe hears
/// every gate access of it.
#[cfg(feature = "test-hooks")]
mod probed {
    use super::*;
    use std::{cell::Cell, cell::RefCell, thread_local};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Event {
        Accessed,
        Stored(u32, u32),
        Masked,
        Unmasking,
    }
    thread_local! {
        pub(super) static ON: Cell<bool> = const { Cell::new(false) };
        pub(super) static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    }
    struct Recorder;
    impl probe::Probe for Recorder {
        fn accessed(&mut self) {
            EVENTS.with_borrow_mut(|e| e.push(Event::Accessed));
        }
        fn stored(&mut self, addr: u32, value: u32) {
            EVENTS.with_borrow_mut(|e| e.push(Event::Stored(addr, value)));
        }
        fn masked(&mut self) {
            EVENTS.with_borrow_mut(|e| e.push(Event::Masked));
        }
        fn unmasking(&mut self) {
            EVENTS.with_borrow_mut(|e| e.push(Event::Unmasking));
        }
    }
    pub(super) fn tick(table: &'static Table) {
        unsafe { probe::monitor_tick::<0>(table, &mut Recorder) };
    }

    fn arm_and_drive(probed: bool) -> (Trace, Vec<Event>) {
        ON.set(probed);
        EVENTS.with_borrow_mut(Vec::clear);
        let trace = record(bench(0), || {
            let mut safe = armed();
            assert_eq!(safe.drive_local(|| DutyTicks::new(1_000)), Ok(()));
            core::mem::forget(safe);
        });
        ON.set(false);
        (trace, EVENTS.with_borrow_mut(core::mem::take))
    }

    #[test]
    fn the_probed_tick_is_the_tick_and_the_probe_hears_each_access() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (plain, none) = arm_and_drive(false);
        assert!(none.is_empty());
        let (traced, events) = arm_and_drive(true);
        // The same register reads and writes, in the same order.
        assert_eq!(plain.writes, traced.writes);
        assert_eq!(plain.reads, traced.reads);
        assert_eq!(plain.write_order, traced.write_order);
        // One release: its window is masked once, and EN's RUN word is stored inside it,
        // each store followed by its access.
        let masked = events.iter().position(|e| *e == Event::Masked).unwrap();
        let unmasking = events.iter().position(|e| *e == Event::Unmasking).unwrap();
        assert!(masked < unmasking);
        assert_eq!(events.iter().filter(|e| **e == Event::Masked).count(), 1);
        assert_eq!(events.iter().filter(|e| **e == Event::Unmasking).count(), 1);
        // The whole window, as lab/safe-outputs counts it (RELEASE_ACCESSES = 11, EN's RUN
        // store at access 5): each callback pinned, so a skipped one moves every later stop.
        use Event::{Accessed as A, Masked as M, Stored, Unmasking as U};
        let window = [
            M,
            A, // m2: latch 0
            A, // latch 1
            Stored(MOTOR.ctrl(), MOTOR.run_ctrl()),
            A,
            A, // its readback
            Stored(EN.ctrl(), EN.run_ctrl()),
            A,
            A, // its readback
            A, // m3: DSB
            A, // m4: latch 0
            A, // latch 1
            A, // core 0 state
            A, // core 1 state
            U,
        ];
        assert_eq!(events[masked..=unmasking], window);
        assert_eq!(window.iter().filter(|e| **e == A).count(), 11);
        for (i, e) in events.iter().enumerate() {
            if matches!(e, Event::Stored(..)) {
                assert_eq!(events[i + 1], Event::Accessed);
            }
        }
        assert!(events.iter().filter(|e| **e == Event::Accessed).count() > 5);
    }
}

/// The monitor's tick after `core` ended in `state` while Armed: the record and its details.
fn armed_then_end(core: u32, state: CoreState) -> Trip {
    let safe = armed();
    unsafe { __end(&TABLE, core, state.word()) };
    at(20_000);
    tick();
    assert_eq!(published_state().state, State::Blocked);
    core::mem::forget(safe);
    read_trip().unwrap()
}

/// Every end of the owner core (`status::stop`, panic, fault) forces the pins itself; the
/// monitor's next tick records `Conditions` (the core's state), not a pin audit of the words
/// that end wrote. Which core ended, and how, is its status word.
#[test]
fn an_owner_end_while_armed_is_recorded_as_conditions() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for state in [CoreState::Stopped, CoreState::Panicked, CoreState::Fault] {
        record(bench(0), || {
            let trip = armed_then_end(1, state);
            assert_eq!(trip.reason, Some(Reason::Conditions), "{state:?}");
            assert_eq!((trip.pin, trip.code), (None, None));
            // The core that ended is its status word's.
            assert_eq!(
                unsafe { rp1_rt::status::__state_word(1) }.load(Relaxed),
                state.word()
            );
            assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
            assert_eq!(crate::read(MOTOR.ctrl() as usize), MOTOR.safe_ctrl());
        });
    }
}

/// A core's end stores its state before it forces: a tick between the two sees some pins still
/// on their RUN words, which is the end in progress, not another writer.
#[test]
fn a_core_end_seen_before_its_force_completed_is_conditions() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for forced_en in [false, true] {
        record(bench(0), || {
            let safe = armed();
            unsafe { rp1_rt::status::__state_word(1) }.store(CoreState::Stopped.word(), Relaxed);
            if forced_en {
                crate::test_mmio::write(EN.ctrl() as usize, EN.safe_ctrl());
            }
            at(20_000);
            tick();
            let trip = read_trip().unwrap();
            assert_eq!(trip.reason, Some(Reason::Conditions));
            assert_eq!(trip.pin, None);
            // The monitor's block forced the rest.
            assert_eq!(crate::read(MOTOR.ctrl() as usize), MOTOR.safe_ctrl());
            core::mem::forget(safe);
        });
    }
}

/// A word that is neither the RUN nor the SAFE word is another writer's even when a core ended
/// in the same period: the pin audit's record wins.
#[test]
fn a_foreign_write_together_with_a_core_end_is_still_a_pin_audit() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (address, value, register) in [
        (
            MOTOR.ctrl() as usize,
            MOTOR.run_ctrl() | 3 << 12,
            PinRegister::Ctrl,
        ),
        (MOTOR.pad_addr() as usize, 0x80, PinRegister::Pad),
    ] {
        record(bench(0), || {
            let safe = armed();
            unsafe { __end(&TABLE, 1, CoreState::Stopped.word()) };
            crate::test_mmio::write(address, value);
            at(20_000);
            tick();
            let trip = read_trip().unwrap();
            assert_eq!(trip.reason, Some(Reason::PinAudit));
            assert_eq!(trip.pin, Some(PinMismatch { gpio: 12, register }));
            core::mem::forget(safe);
        });
    }
}

/// A report (a trip code, a dropped `Safe`) before the end keeps its `Latch` record.
#[test]
fn a_report_before_a_core_end_keeps_its_latch_record() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for dropped in [false, true] {
        record(bench(0), || {
            let safe = armed();
            if dropped {
                drop(safe);
            } else {
                safe.trip(9);
                core::mem::forget(safe);
            }
            unsafe { __end(&TABLE, 1, CoreState::Stopped.word()) };
            at(20_000);
            tick();
            let trip = read_trip().unwrap();
            assert_eq!(trip.reason, Some(Reason::Latch));
            let code = if dropped { TripCode::DROPPED } else { 9 };
            assert_eq!(trip.code, Some(TripCode { core: 1, code }));
        });
    }
}

/// A core that is not running but never ended (not started) is `Conditions` too, and the audit
/// boundary is the same as for an end: a SAFE CTRL passes, a CTRL outside RUN and SAFE or a
/// wrong PAD is still that pin's `PinAudit`.
#[test]
fn a_core_that_is_not_running_but_not_ended_is_conditions() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for foreign in [
        None,
        Some((MOTOR.ctrl() as usize, MOTOR.safe_ctrl(), None)),
        Some((
            MOTOR.ctrl() as usize,
            MOTOR.run_ctrl() | 1 << 12,
            Some(PinRegister::Ctrl),
        )),
        Some((MOTOR.pad_addr() as usize, 0x80, Some(PinRegister::Pad))),
    ] {
        record(bench(0), || {
            let safe = armed();
            unsafe { rp1_rt::status::__state_word(1) }.store(CoreState::NotStarted.word(), Relaxed);
            if let Some((address, value, _)) = foreign {
                crate::test_mmio::write(address, value);
            }
            at(20_000);
            tick();
            let trip = read_trip().unwrap();
            match foreign.and_then(|(_, _, register)| register) {
                None => {
                    assert_eq!(trip.reason, Some(Reason::Conditions));
                    assert_eq!(trip.pin, None);
                }
                Some(register) => {
                    assert_eq!(trip.reason, Some(Reason::PinAudit));
                    assert_eq!(trip.pin, Some(PinMismatch { gpio: 12, register }));
                }
            }
            core::mem::forget(safe);
        });
    }
}

/// `status::stop` on the monitor core masks nothing: its own SysTick records `Conditions`.
#[test]
fn a_stopped_monitor_core_records_its_own_end() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    record(bench(0), || {
        let trip = armed_then_end(0, CoreState::Stopped);
        assert_eq!(trip.reason, Some(Reason::Conditions));
        assert_eq!(trip.pin, None);
    });
}

/// A panicked or faulted monitor core's SysTick is masked: no tick records anything, the
/// backstop on the other core reports one stall after 4S and forces every tick after it.
#[test]
fn a_parked_monitor_core_is_kept_forced_by_the_backstop_without_a_record() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let trace = record(bench(0), || {
        let safe = armed();
        unsafe { io::init_backstop(1) };
        let backstop = || unsafe { __backstop_tick(&TABLE) };
        backstop();
        unsafe { __end(&TABLE, 0, CoreState::Panicked.word()) };
        // A RUN word written after the end, as a release overwriting it would leave.
        crate::test_mmio::write(EN.ctrl() as usize, EN.run_ctrl());
        crate::test_mmio::write(0, 0);
        at(15_000 + 20_000);
        backstop();
        assert_eq!(load(Word::Latch(1)), 1);
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        crate::test_mmio::write(EN.ctrl() as usize, EN.run_ctrl());
        at(15_000 + 25_000);
        backstop();
        assert_eq!(crate::read(EN.ctrl() as usize), EN.safe_ctrl());
        // The monitor recorded nothing after the arm: its record is still the release's.
        assert_eq!(published_state().state, State::Armed);
        assert_eq!(read_trip().and_then(|trip| trip.reason), None);
        core::mem::forget(safe);
    });
    assert!(trace.writes.contains(&(EN.ctrl() as usize, EN.safe_ctrl())));
}

/// The record's order is the code's: clk_sys first (no pin read), then progress (no audit),
/// then the pin audit. A foreign CTRL together with an owner end is `PinAudit` only on a tick
/// that reaches the audit.
#[test]
fn a_foreign_write_with_a_core_end_yields_to_clock_and_progress() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (clock_off, now, reason) in [
        (true, 25_000, Reason::Clock),
        (false, 40_001, Reason::Conditions),
        (false, 25_000, Reason::PinAudit),
    ] {
        record(bench(0), || {
            let safe = armed();
            // The monitor sees the last service change at 20 ms; P = 20 ms.
            at(20_000);
            tick();
            assert_eq!(published_state().state, State::Armed);
            unsafe { __end(&TABLE, 1, CoreState::Stopped.word()) };
            crate::test_mmio::write(MOTOR.ctrl() as usize, MOTOR.run_ctrl() | 1 << 12);
            if clock_off {
                switch_clk_sys(false);
            }
            at(now);
            tick();
            let trip = read_trip().unwrap();
            assert_eq!(trip.reason, Some(reason), "clock_off={clock_off} at {now}");
            core::mem::forget(safe);
        });
    }
}

/// The monitor with a lease: Linux's side is a store to `LEASE` in the host's link page.
mod leased {
    use super::*;
    use lease::Word as Link;

    const LINK: [Link; 6] = [
        Link::Lease,
        Link::SafeState,
        Link::TripArm,
        Link::TripReason,
        Link::TripAtLow,
        Link::TripAtHigh,
    ];
    const LEASE_US: u32 = 25_000;

    fn link(word: Link) -> u32 {
        unsafe { rp1_rt::status::__link_word(word.offset()) }.load(Relaxed)
    }
    fn set(word: Link, value: u32) {
        unsafe { rp1_rt::status::__link_word(word.offset()) }.store(value, Relaxed);
    }
    fn tick<const L: u32>(now: u64) {
        at(now);
        unsafe { __monitor_tick::<L>(&TABLE) };
    }
    /// `SHM_STATUS`, as `enable` or the PERSTn interrupt stores it.
    fn set_window(status: u32) {
        unsafe { rp1_rt::status::__link_word(rp1_proto::link::SHM_STATUS) }.store(status, Relaxed);
    }
    /// `(state, arm)` as Linux reads it.
    fn state() -> (State, u32) {
        let state = SafeState::from_word(link(Link::SafeState)).unwrap();
        (state.state, state.arm)
    }
    /// `TRIP_ARM`, `TRIP_REASON` and the time.
    fn record_words() -> (u32, u32, u64) {
        let at = u64::from(link(Link::TripAtHigh)) << 32 | u64::from(link(Link::TripAtLow));
        (link(Link::TripArm), link(Link::TripReason), at)
    }
    fn driven_words() -> [u32; 2] {
        [EN, MOTOR].map(|pin| crate::read(pin.ctrl() as usize))
    }
    const RUN: [u32; 2] = [EN.run_ctrl(), MOTOR.run_ctrl()];
    const SAFE: [u32; 2] = [EN.safe_ctrl(), MOTOR.safe_ctrl()];

    /// Offer `arm` at `now`, taken by Linux, prepared and released at `now + 10 ms`; the last
    /// feed was seen by that tick.
    fn arm<const L: u32>(safe: &mut Safe<Motor, Leased>, arm: u32, now: u64) {
        tick::<L>(now);
        assert_eq!(state(), (State::Idle, arm));
        assert_eq!(safe.service(), Phase::Offered);
        set(Link::Lease, arm << 4 | 1);
        tick::<L>(now + 5_000);
        assert_eq!(state(), (State::Preparing, arm));
        assert_eq!(safe.service(), Phase::Preparing);
        at(now + 5_200);
        safe.service();
        assert_eq!(driven_words(), SAFE);
        set(Link::Lease, arm << 4 | 2);
        tick::<L>(now + 10_000);
        assert_eq!(state(), (State::Armed, arm));
        assert_eq!(safe.service(), Phase::Armed);
        assert_eq!(driven_words(), RUN);
    }
    /// The first arm, released at 15 ms.
    fn armed<const L: u32>() -> Safe<Motor, Leased> {
        for word in LINK {
            set(word, 0);
        }
        unsafe { io::init_monitor() };
        tick::<L>(0);
        assert_eq!(state(), (State::Blocked, 0));
        let mut safe = create_as(&TABLE, PWM_TICKS).unwrap();
        arm::<L>(&mut safe, 1, 5_000);
        safe
    }
    fn on_bench(f: impl FnOnce()) -> Trace {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        set_window(rp1_proto::link::SHM_READY);
        let trace = record(bench(0), f);
        set_window(0);
        trace
    }

    /// A client asks for the arm, and a PCIe reset takes the window before the monitor looks, or
    /// while the owner prepares: the ticks that would have released it end it instead, and no
    /// arm is offered again.
    #[test]
    fn a_request_from_before_the_window_was_lost_releases_nothing() {
        use rp1_proto::link::SHM_WINDOW_LOST;
        for lost_at in [10_000, 15_000] {
            let trace = on_bench(|| {
                for word in LINK {
                    set(word, 0);
                }
                unsafe { io::init_monitor() };
                let mut safe: Safe<Motor, Leased> = create_as(&TABLE, PWM_TICKS).unwrap();
                tick::<LEASE_US>(0);
                tick::<LEASE_US>(5_000);
                assert_eq!(state(), (State::Idle, 1));
                set(Link::Lease, 1 << 4 | 1);
                for n in 2..=400 {
                    if n * 5_000 == lost_at {
                        set_window(SHM_WINDOW_LOST);
                    }
                    tick::<LEASE_US>(n * 5_000);
                    safe.service();
                    at(n * 5_000 + 200);
                    safe.service();
                    if n * 5_000 >= lost_at {
                        assert_eq!(state(), (State::Blocked, 1), "tick {n}");
                    }
                }
                assert_eq!(record_words(), (1, Reason::Conditions as u32, lost_at));
                core::mem::forget(safe);
            });
            let run = (EN.ctrl() as usize, EN.run_ctrl());
            assert!(!trace.writes.contains(&run), "lost at {lost_at}");
        }
    }

    #[test]
    fn an_arm_ends_at_the_tick_after_the_window_was_lost() {
        on_bench(|| {
            let mut safe = armed::<LEASE_US>();
            // Still fed by a store that was on its way.
            set(Link::Lease, 1 << 4 | 3);
            set_window(rp1_proto::link::SHM_WINDOW_LOST);
            tick::<LEASE_US>(20_000);
            assert_eq!(record_words(), (1, Reason::Conditions as u32, 20_000));
            assert_eq!(driven_words(), SAFE);
            assert_eq!(safe.service(), Phase::Blocked(Some(Reason::Conditions)));
            core::mem::forget(safe);
        });
    }

    #[test]
    fn linux_arms_and_only_commands_of_that_arm_are_driven() {
        let trace = on_bench(|| {
            let mut safe = armed::<LEASE_US>();
            assert_eq!(safe.drive(1, || DutyTicks::new(1_000)), Ok(()));
            for arm in [0, 2] {
                let refused = safe.drive(arm, || unreachable!());
                assert_eq!(refused, Err(Refused::Stale), "{arm}");
            }
            core::mem::forget(safe);
        });
        let duties = trace.writes.iter().filter(|w| w.0 == DUTY0);
        assert_eq!(duties.map(|w| w.1).collect::<Vec<_>>(), [0, 0, 0, 1_000]);
    }

    /// The last feed is seen at 15 ms. The arm holds at exactly L and ends past it, whether or
    /// not L is a multiple of S, so FORCE starts at most L + S + the tick's delay after it.
    #[test]
    fn an_unfed_lease_expires_after_l_and_not_before() {
        fn expires<const L: u32>(ticks: &[u64]) {
            on_bench(|| {
                let mut safe = armed::<L>();
                let (last, held) = ticks.split_last().unwrap();
                for &now in held {
                    tick::<L>(now);
                    assert_eq!(state(), (State::Armed, 1), "L {L} at {now}");
                    assert_eq!(safe.service(), Phase::Armed);
                }
                tick::<L>(*last);
                assert_eq!(state(), (State::Blocked, 1), "L {L} at {last}");
                assert_eq!(driven_words(), SAFE);
                assert_eq!(record_words(), (1, Reason::Expired as u32, *last));
                assert_eq!(safe.service(), Phase::Blocked(Some(Reason::Expired)));
                assert_eq!(
                    safe.drive(1, || unreachable!()),
                    Err(Refused::Tripped(Some(Reason::Expired)))
                );
                core::mem::forget(safe);
            });
        }
        let on_time = |from: u64, to: u64| (from..=to).step_by(5_000).collect::<Vec<_>>();
        expires::<25_000>(&on_time(20_000, 45_000));
        expires::<22_000>(&on_time(20_000, 40_000));
        // A tick at exactly L, and one a microsecond later.
        expires::<22_000>(&[20_000, 25_000, 30_000, 37_000, 37_001]);
    }

    /// Feeds end while the owner prepares: the release does not start a new L.
    #[test]
    fn a_feed_from_before_the_release_counts_while_armed() {
        on_bench(|| {
            for word in LINK {
                set(word, 0);
            }
            unsafe { io::init_monitor() };
            tick::<LEASE_US>(0);
            let mut safe: Safe<Motor, Leased> = create_as(&TABLE, PWM_TICKS).unwrap();
            tick::<LEASE_US>(5_000);
            set(Link::Lease, 1 << 4 | 1);
            tick::<LEASE_US>(10_000);
            assert_eq!(state(), (State::Preparing, 1));
            // The last word Linux wrote is seen at 10 ms; the owner is slow until 20 ms.
            tick::<LEASE_US>(15_000);
            at(15_200);
            safe.service();
            at(15_400);
            safe.service();
            tick::<LEASE_US>(20_000);
            assert_eq!(state(), (State::Armed, 1));
            assert_eq!(driven_words(), RUN);
            for now in [25_000, 30_000, 35_000] {
                tick::<LEASE_US>(now);
                assert_eq!(state(), (State::Armed, 1), "at {now}");
                safe.service();
            }
            tick::<LEASE_US>(40_000);
            assert_eq!(record_words(), (1, Reason::Expired as u32, 40_000));
            assert_eq!(driven_words(), SAFE);
            core::mem::forget(safe);
        });
    }

    #[test]
    fn feeds_keep_the_arm_and_a_repeated_word_does_not() {
        on_bench(|| {
            let mut safe = armed::<LEASE_US>();
            for n in 1..=20u64 {
                set(Link::Lease, 1 << 4 | (n as u32 % 15 + 1));
                tick::<LEASE_US>(15_000 + 5_000 * n);
                assert_eq!(state(), (State::Armed, 1));
                safe.service();
            }
            for n in 1..=6 {
                tick::<LEASE_US>(115_000 + 5_000 * n);
                safe.service();
            }
            assert_eq!(record_words(), (1, Reason::Expired as u32, 145_000));
            core::mem::forget(safe);
        });
    }

    #[test]
    fn a_cancel_or_another_arm_ends_the_arm_at_the_next_tick() {
        for word in [1 << 4, 0, 2 << 4 | 1, u32::MAX] {
            on_bench(|| {
                let mut safe = armed::<LEASE_US>();
                set(Link::Lease, word);
                tick::<LEASE_US>(20_000);
                assert_eq!(state(), (State::Blocked, 1), "{word:#x}");
                assert_eq!(record_words(), (1, Reason::Disarm as u32, 20_000));
                assert_eq!(driven_words(), SAFE);
                assert_eq!(safe.service(), Phase::Blocked(Some(Reason::Disarm)));
                core::mem::forget(safe);
            });
        }
    }

    /// After a trip the monitor offers a new number, and the old word, fed or not, starts
    /// nothing. The record stays through the next offer and arm.
    #[test]
    fn the_next_arm_needs_a_new_request_and_keeps_the_last_record() {
        on_bench(|| {
            let mut safe = armed::<LEASE_US>();
            set(Link::Lease, 1 << 4);
            tick::<LEASE_US>(20_000);
            let tripped = (1, Reason::Disarm as u32, 20_000);
            let mut now = 25_000;
            while state().0 != State::Idle {
                set(Link::Lease, 1 << 4 | (now / 5_000 % 15 + 1) as u32);
                tick::<LEASE_US>(now);
                safe.service();
                now += 5_000;
                assert!(now < 2_000_000);
            }
            // At least a second after the first offer, at 5 ms.
            assert_eq!(now - 5_000, 1_005_000);
            for _ in 0..10 {
                set(Link::Lease, 1 << 4 | (now / 5_000 % 15 + 1) as u32);
                tick::<LEASE_US>(now);
                assert_eq!(safe.service(), Phase::Offered);
                now += 5_000;
            }
            assert_eq!(state(), (State::Idle, 2));
            assert_eq!(driven_words(), SAFE);
            assert_eq!(record_words(), tripped);
            arm::<LEASE_US>(&mut safe, 2, now);
            assert_eq!(record_words(), tripped);
            // Data of the first arm.
            assert_eq!(safe.drive(1, || unreachable!()), Err(Refused::Stale));
            core::mem::forget(safe);
        });
    }

    /// The owner sees Blocked for arm 1 and is held up while arm 2 is offered and cancelled:
    /// arm 2's reason is not reported as arm 1's.
    #[test]
    fn a_reason_of_a_later_arm_is_not_given_for_the_owners() {
        on_bench(|| {
            let safe = armed::<LEASE_US>();
            tick::<LEASE_US>(45_000);
            let seen = safe.state();
            assert_eq!((seen.state, seen.arm), (State::Blocked, 1));
            let expired = Some(Reason::Expired);
            assert_eq!(safe.phase(seen), Phase::Blocked(expired));
            assert_eq!(safe.not_armed(seen), Refused::Tripped(expired));
            // No progress is due yet at the next offer.
            store(Word::Progress, 77);
            tick::<LEASE_US>(1_005_000);
            assert_eq!(state(), (State::Idle, 2));
            set(Link::Lease, 2 << 4);
            tick::<LEASE_US>(1_010_000);
            assert_eq!(record_words(), (2, Reason::Disarm as u32, 1_010_000));
            assert_eq!(safe.phase(seen), Phase::Blocked(None));
            assert_eq!(safe.not_armed(seen), Refused::Tripped(None));
            core::mem::forget(safe);
        });
    }

    #[test]
    fn the_copy_for_linux_is_ordered_and_repairs_stray_stores() {
        on_bench(|| {
            let safe = armed::<LEASE_US>();
            // Past the deadline, at a time that needs both halves of the clock.
            tick::<LEASE_US>(1 << 32 | 20_000);
            let words = LINK[1..].iter().map(|&word| link(word));
            let words: Vec<u32> = words.collect();
            assert_eq!(words, [1 << 4 | 5, 1, Reason::Expired as u32, 20_000, 1]);
            for word in &LINK[1..] {
                set(*word, u32::MAX);
            }
            io::MIRRORED.take();
            tick::<LEASE_US>(1 << 32 | 25_000);
            // The next offer is due by now; the record stays.
            assert_eq!(state(), (State::Idle, 2));
            assert_eq!(
                LINK[2..].iter().map(|&w| link(w)).collect::<Vec<_>>(),
                words[1..]
            );
            assert_eq!(
                io::MIRRORED.take(),
                [
                    Some(Link::TripArm),
                    None,
                    Some(Link::TripReason),
                    Some(Link::TripAtLow),
                    Some(Link::TripAtHigh),
                    None,
                    Some(Link::SafeState),
                ]
            );
            core::mem::forget(safe);
        });
    }

    #[test]
    fn without_a_lease_the_link_page_is_not_used() {
        on_bench(|| {
            for word in LINK {
                set(word, 0x5a5a_5a5a);
            }
            // Nor does a lost window end the arm of an owner that asks for itself.
            set_window(rp1_proto::link::SHM_WINDOW_LOST);
            let safe = super::armed();
            assert!(LINK.iter().all(|&word| link(word) == 0x5a5a_5a5a));
            core::mem::forget(safe);
        });
    }

    #[test]
    fn a_leased_safe_moves_into_a_slot_of_its_core() {
        static SLOT: SafeSlot<Motor, 0, 4, Leased> = SafeSlot::new();
        on_bench(|| {
            let safe = armed::<LEASE_US>();
            assert!(SLOT.put(safe).is_ok());
            assert_eq!(SLOT.try_with(|safe| safe.service()), Some(Phase::Armed));
        });
    }
}
