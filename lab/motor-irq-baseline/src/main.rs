#![no_std]
#![no_main]

#[path = "../../irq-proof/src/stack.rs"]
mod stack;
#[path = "../../status-nonce.rs"]
mod status_nonce;
#[path = "../trace.rs"]
mod trace;

use core::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use embedded_hal::digital::{InputPin, OutputPin};
use rp1_hal::{
    fugit::ExtU32,
    gpio::{Input, Output, Pin},
    log,
    timer::{Alarm, Error, Instant32, Timer},
};
use rp1_rt::{Proc0, Proc1, entry, interrupt, interrupt::Slot};
use trace::{DEADLINES, HEADER_WORDS, PERIOD_US, SAMPLE_WORDS, Trace};

rp1_rt::bind!();

const PRIORITY: u8 = 2;
const PROBES: u32 = 100;
const MAGIC: u32 = 0x4d30_5452;

static ENTRIES: AtomicU32 = AtomicU32::new(0);
static UNEXPECTED: AtomicU32 = AtomicU32::new(0);
static FAIL: AtomicBool = AtomicBool::new(false);
static ENTERED: AtomicU32 = AtomicU32::new(0);
static EXITED: AtomicU32 = AtomicU32::new(0);
static MASK_BEGIN: AtomicU32 = AtomicU32::new(0);
static MASK_END: AtomicU32 = AtomicU32::new(0);
static MARKER: AtomicU32 = AtomicU32::new(0);
static MASK_STATES: AtomicU32 = AtomicU32::new(0);

struct AlarmTrace<const N: u8> {
    alarm: Alarm<N>,
    pin: Pin<13, Output>,
    sense: Pin<23, Input>,
    next: Instant32,
}

macro_rules! baseline {
    ($core:literal, $owner:ident, $peer:ident, $alarm:literal, $line:literal,
     $handler:ident, $token:ident, $resources:ident, $peer_resources:ident) => {
        static CONTROL: Slot<Option<AlarmTrace<$alarm>>, $core, PRIORITY> = Slot::empty();

        #[interrupt($owner)]
        fn $handler() {
            let entered = Timer::new().now_32().ticks();
            let before = masks();
            let seq = ENTRIES.load(Relaxed);
            let mask_begin = Timer::new().now_32().ticks();
            let fired = CONTROL.with(|control| {
                if !control.alarm.try_expired() || seq >= DEADLINES {
                    control.alarm.clear_interrupt();
                    return false;
                }
                let expected = seq & 1 == 0;
                control.pin.set_state(expected.into()).unwrap();
                let marker = Timer::new().now_32().ticks();
                control.alarm.clear_interrupt();
                if control.sense.is_high().unwrap() != expected {
                    FAIL.store(true, Relaxed);
                }
                MARKER.store(marker, Relaxed);
                MASK_STATES.store(masks() << 9 | before, Relaxed);
                control.next += PERIOD_US.micros();
                if seq + 1 < DEADLINES && control.alarm.try_arm(control.next).is_err() {
                    FAIL.store(true, Relaxed);
                }
                true
            });
            let mask_end = Timer::new().now_32().ticks();
            let after = masks();
            if fired != Some(true) {
                UNEXPECTED.store(UNEXPECTED.load(Relaxed) + 1, Relaxed);
            } else {
                ENTERED.store(entered, Relaxed);
                MASK_BEGIN.store(mask_begin, Relaxed);
                MASK_END.store(mask_end, Relaxed);
                MASK_STATES.store(MASK_STATES.load(Relaxed) | (after << 18), Relaxed);
                EXITED.store(Timer::new().now_32().ticks(), Relaxed);
                ENTRIES.store(seq + 1, Release);
            }
            rp1_rt::send_event();
        }

        #[entry($owner)]
        fn measured(mut core: core_type!($owner), mut p: rp1::$resources) -> ! {
            // Paint before enabling any resources used by the scoring window.
            let watermark = unsafe { stack::paint($core) };
            start_core!($owner, core, p);
            let run = unsafe { status_nonce::WORD.read_volatile() };
            let block = p.link.open().unwrap().trace;
            run_baseline(
                p.$token,
                p.irq.$handler,
                (p.pins.gpio13.into_output(false), p.pins.gpio23.into_input()),
                &CONTROL,
                block,
                run,
                watermark,
            );
            park()
        }

        #[entry($peer)]
        fn other(mut core: core_type!($peer), mut p: rp1::$peer_resources) -> ! {
            start_core!($peer, core, p);
            park()
        }
    };
}

macro_rules! core_type {
    (proc0) => {
        Proc0
    };
    (proc1) => {
        Proc1
    };
}

macro_rules! start_core {
    (proc0, $core:ident, $p:ident) => {
        let mut sys = rp1::platform::prepare(&mut $core, $p.platform)
            .and_then(|prepared| prepared.start())
            .unwrap();
        let nonce = status_nonce::publish(&sys.report);
        log!(
            "MOTOR_IRQ_BOOT run={nonce:08x} PLAT_INIT ok=1 {}\n",
            sys.report
        )
        .unwrap();
        $p.proc1.launch(&mut $core).unwrap();
        rp1::link::enable_on_request(&mut sys.pcie, &mut $p.irq.IO_BANK0, 10.secs()).unwrap();
    };
    (proc1, $core:ident, $p:ident) => {
        let _ = (&mut $core, &mut $p);
    };
}

include!(concat!(env!("OUT_DIR"), "/alarm.rs"));

fn run_baseline<const C: u8, const N: u8, const I: u8>(
    mut alarm: Alarm<N>,
    mut irq: interrupt::Binding<interrupt::AlarmIrq<N>, I, C>,
    (pin, sense): (Pin<13, Output>, Pin<23, Input>),
    control: &Slot<Option<AlarmTrace<N>>, C, PRIORITY>,
    mut trace: rp1_link::Block<Trace>,
    run: u32,
    watermark: stack::Watermark,
) {
    let timer = Timer::new();
    irq.set_priority(interrupt::Priority::new(PRIORITY).unwrap());
    alarm.cancel();
    alarm.clear_interrupt();
    irq.unpend();
    alarm.enable_interrupt();

    let mut expired_ok = 0;
    for _ in 0..PROBES {
        let past = timer.now_32() - 1.micros();
        expired_ok += u32::from(alarm.try_arm(past) == Err(Error::Timeout));
    }
    let mut cancelled_ok = 0;
    for _ in 0..PROBES {
        let deadline = timer.now_32() + 200.micros();
        let armed = alarm.try_arm(deadline).is_ok();
        alarm.cancel();
        // Verify that no latch appeared after the cancelled compare passed.
        timer.delay_polling(201.micros()).unwrap();
        cancelled_ok += u32::from(armed && !alarm.try_expired() && !irq.is_pending());
        alarm.clear_interrupt();
        irq.unpend();
    }

    let first = timer.now_32() + 2.secs();
    log!("MOTOR_IRQ_START run={run:08x} core={C} alarm={N} priority={PRIORITY} first={} period_us={PERIOD_US}\n", first.ticks()).unwrap();
    alarm.try_arm(first).unwrap();
    control
        .put(AlarmTrace {
            alarm,
            pin,
            sense,
            next: first,
        })
        .ok()
        .unwrap();
    irq.enable();
    // Sole declared writer. The consumer takes the final snapshot after this section commits.
    let mut writer = unsafe { trace.begin_write() };
    let mut seen = 0;
    let mut max_late = 0;
    let mut max_mask = 0;
    let mut missed = 0;
    while seen != DEADLINES {
        let count = ENTRIES.load(Acquire);
        if count == seen {
            rp1_rt::wait_for_event();
            continue;
        }

        let entered = ENTERED.load(Relaxed);
        let mask_start = MASK_BEGIN.load(Relaxed);
        let mask_end = MASK_END.load(Relaxed);
        let marker = MARKER.load(Relaxed);
        let states = MASK_STATES.load(Relaxed);
        let exited = EXITED.load(Relaxed);
        let snapshot = ENTRIES.load(Acquire);
        if snapshot != count {
            continue;
        }
        missed += count - seen - 1;
        let compare = first.ticks().wrapping_add((count - 1) * PERIOD_US);
        max_late = max_late.max(entered.wrapping_sub(compare));
        // The timer blocks its own re-entry while active. Its Slot interval is
        // contained in that interval, so the union is measured once.
        max_mask = max_mask.max(exited.wrapping_sub(entered) + 1);
        let offset = HEADER_WORDS + (count - 1) as usize * SAMPLE_WORDS;
        writer
            .write_words(
                offset,
                &[entered, mask_start, marker, mask_end, exited, states],
            )
            .unwrap();
        seen = count;
    }
    irq.disable();
    let mut control = control.take().unwrap();
    control.alarm.disable_interrupt();
    control.alarm.cancel();
    control.alarm.clear_interrupt();
    irq.unpend();
    let free = watermark.free_bytes();
    let unexpected = UNEXPECTED.load(Relaxed);
    writer
        .write_words(
            0,
            &[
                MAGIC,
                run,
                u32::from(C),
                u32::from(N),
                first.ticks(),
                seen,
                expired_ok,
                cancelled_ok,
            ],
        )
        .unwrap();
    writer.commit();
    rp1_link::flush_window();

    let elapsed = EXITED.load(Relaxed).wrapping_sub(first.ticks());
    let result = if max_late <= 50
        && max_mask <= 100
        && elapsed <= 120_000_000
        && expired_ok == PROBES
        && cancelled_ok == PROBES
        && missed == 0
        && unexpected == 0
        && free > 0
        && !FAIL.load(Relaxed)
    {
        "PASS"
    } else {
        "FAIL"
    };
    let stack = stack::declared(u32::from(C));
    log!("MOTOR_IRQ_BASELINE_END run={run:08x} core={C} alarm={N} ticks={seen} missed={missed} duplicate={unexpected} late_max_us={max_late} mask_max_us={max_mask} elapsed_us={elapsed} expired={expired_ok} cancelled={cancelled_ok} stack_bytes={stack} stack_free={free} result={result}\n").unwrap();
}

#[inline(always)]
fn masks() -> u32 {
    let base: u32;
    let pri: u32;
    unsafe {
        core::arch::asm!("mrs {base}, BASEPRI", "mrs {pri}, PRIMASK",
            base = out(reg) base, pri = out(reg) pri, options(nostack, preserves_flags));
    }
    base | (pri << 8)
}

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
