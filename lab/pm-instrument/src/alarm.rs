//! Priority-2 compare latency and the same-core interrupt workload.

use crate::rp1;
use crate::{STARTED, clock::*};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::{
    log,
    timer::{Alarm, Error, Instant32},
};
use rp1_rt::interrupt::{AlarmIrq, Binding, Priority};

const TIMER_INTR: usize = 0x400a_c034;
const TIMER_ALARM0: usize = 0x400a_c010;
const PERIOD: u32 = 1000;
const SAMPLES: u32 = 100_000;

const COMPARE: u32 = 0;
const HOLD: u32 = 1;
const LOAD: u32 = 2;

// Each core has its own DSRAM. Only its alarm ISR writes the sample and count.
static MODE: AtomicU32 = AtomicU32::new(COMPARE);
static COUNT: AtomicU32 = AtomicU32::new(0);
static BAD: AtomicU32 = AtomicU32::new(0);
static CYCLE: AtomicU32 = AtomicU32::new(0);
static US: AtomicU32 = AtomicU32::new(0);
static SPAN: AtomicU32 = AtomicU32::new(0);
static SPAN_US: AtomicU32 = AtomicU32::new(0);
static LOAD_NEXT: AtomicU32 = AtomicU32::new(0);
pub static HELD: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub fn on_irq<const A: u8>() {
    let first = stamp();
    let us = now();
    let fired = read(TIMER_INTR) & (1 << A) != 0;
    write(TIMER_INTR, 1 << A);
    match MODE.load(Relaxed) {
        HOLD => {
            HELD.store(u32::from(crate::monitor::hold_pending()), Relaxed);
        }
        LOAD => {
            let next = LOAD_NEXT.load(Relaxed).wrapping_add(PERIOD);
            if fired && (next.wrapping_sub(now()) as i32) > 20 {
                LOAD_NEXT.store(next, Relaxed);
                write(TIMER_ALARM0 + usize::from(A) * 4, next);
            } else {
                BAD.store(BAD.load(Relaxed) + 1, Relaxed);
            }
            wait_us(11);
        }
        _ => {
            if !fired {
                BAD.store(BAD.load(Relaxed) + 1, Relaxed);
            }
            CYCLE.store(first, Relaxed);
            US.store(us, Relaxed);
            SPAN_US.store(now().wrapping_sub(us), Relaxed);
            SPAN.store(elapsed(first, stamp()), Relaxed);
        }
    }
    COUNT.store(COUNT.load(Relaxed) + 1, Relaxed);
    rp1_rt::send_event();
}

pub fn hold_mode() {
    MODE.store(HOLD, Relaxed);
}

pub fn compare_mode() {
    MODE.store(COMPARE, Relaxed);
}

pub fn probes<const A: u8, const I: u8, const C: u8>(
    alarm: &mut Alarm<A>,
    irq: &mut Binding<AlarmIrq<A>, I, C>,
) {
    irq.disable();
    irq.set_priority(Priority::control::<2>());
    alarm.cancel();
    alarm.clear_interrupt();
    irq.unpend();
    alarm.enable_interrupt();
    let mut past = 0;
    let mut cancelled = 0;
    for _ in 0..100 {
        let off = Instant32::from_ticks(now().wrapping_sub(1));
        past += u32::from(alarm.try_arm(off) == Err(Error::Timeout));
        let end = now().wrapping_add(200);
        let armed = alarm.try_arm(Instant32::from_ticks(end)).is_ok();
        alarm.cancel();
        wait_us(201);
        cancelled += u32::from(armed && !alarm.try_expired() && !irq.is_pending());
        alarm.clear_interrupt();
        irq.unpend();
    }
    log!("PM_ALARM_CHECK core={C} alarm={A} past={past} cancelled={cancelled}\n").unwrap();
}

#[rp1_rt::isram]
fn busy() {
    let _ = STARTED.load(Relaxed);
    unsafe {
        core::arch::asm!(
            ".rept 32",
            "nop.w",
            ".endr",
            options(nomem, nostack, preserves_flags)
        );
    }
}

#[derive(Default)]
struct Summary {
    count: u32,
    missed: u32,
    invalid: u32,
    old_max: u32,
    old_span: u32,
    span: u32,
    edge_width: u32,
    lo_min: u32,
    lo_max: u32,
    hi_min: u32,
    hi_max: u32,
}

impl Summary {
    fn sample(&mut self, deadline: u32) {
        let entered = CYCLE.load(Relaxed);
        let late = US.load(Relaxed).wrapping_sub(deadline);
        self.old_max = self.old_max.max(late);
        self.old_span = self.old_span.max(SPAN_US.load(Relaxed));
        self.span = self.span.max(SPAN.load(Relaxed));
        let Some(edge) = edge(None) else {
            self.invalid += 1;
            return;
        };
        let ticks = edge.us.wrapping_sub(deadline);
        let width = elapsed(edge.lo, edge.hi);
        self.edge_width = self.edge_width.max(width);
        if ticks == 0 || ticks > 100 || width > 200 || late > 100 {
            self.invalid += 1;
            return;
        }
        // Edge is after the deadline. Project each end backwards using the independently
        // guarded rate range. A compare IRQ cannot enter before its deadline.
        let lo = signed_elapsed(edge.hi, entered) + (199 * ticks) as i32;
        let hi = signed_elapsed(edge.lo, entered) + (201 * ticks) as i32;
        if hi < 0 || lo > hi || hi > 30_000 {
            self.invalid += 1;
            return;
        }
        let lo = lo.max(0) as u32;
        let hi = hi as u32;
        self.lo_min = self.lo_min.min(lo);
        self.lo_max = self.lo_max.max(lo);
        self.hi_min = self.hi_min.min(hi);
        self.hi_max = self.hi_max.max(hi);
        self.count += 1;
    }
}

pub fn measure<const A: u8, const I: u8, const C: u8>(
    alarm: &mut Alarm<A>,
    irq: &mut Binding<AlarmIrq<A>, I, C>,
    loaded: bool,
) {
    let mut summary = Summary {
        lo_min: u32::MAX,
        hi_min: u32::MAX,
        ..Summary::default()
    };
    let start = now();
    let first = start.wrapping_add(PERIOD);
    COUNT.store(0, Relaxed);
    BAD.store(0, Relaxed);
    irq.enable();
    for i in 0..SAMPLES {
        let deadline = first.wrapping_add(i * PERIOD);
        let before = COUNT.load(Relaxed);
        if alarm.try_arm(Instant32::from_ticks(deadline)).is_err() {
            summary.missed += 1;
            alarm.cancel();
            continue;
        }
        while COUNT.load(Relaxed) == before {
            if loaded {
                busy();
            } else {
                rp1_rt::wait_for_event();
            }
        }
        if COUNT.load(Relaxed).wrapping_sub(before) != 1 {
            summary.missed += 1;
        }
        summary.sample(deadline);
    }
    irq.disable();
    alarm.cancel();
    alarm.clear_interrupt();
    irq.unpend();
    let name = if loaded { "loaded" } else { "idle" };
    let d = summary;
    log!(
        "PM_M0 core={C} alarm={A} row={name} n={} entries={} elapsed_us={} missed={} bad={} invalid={} old_max={} old_span={} span={} edge={} lo_min={} lo_max={} hi_min={} hi_max={}\n",
        d.count, COUNT.load(Relaxed), now().wrapping_sub(start), d.missed, BAD.load(Relaxed),
        d.invalid, d.old_max, d.old_span, d.span, d.edge_width, d.lo_min, d.lo_max, d.hi_min, d.hi_max,
    )
    .unwrap();
}

pub fn load_start(alarm: &mut Alarm<1>, irq: &mut Binding<AlarmIrq<1>, 27, 1>) {
    irq.disable();
    irq.unpend();
    irq.set_priority(Priority::new(3).unwrap());
    alarm.clear_interrupt();
    MODE.store(LOAD, Relaxed);
    COUNT.store(0, Relaxed);
    BAD.store(0, Relaxed);
    let first = now().wrapping_add(PERIOD);
    LOAD_NEXT.store(first, Relaxed);
    alarm.try_arm(Instant32::from_ticks(first)).unwrap();
    irq.enable();
}

pub fn load_stop(alarm: &mut Alarm<1>, irq: &mut Binding<AlarmIrq<1>, 27, 1>) -> u32 {
    irq.disable();
    alarm.cancel();
    alarm.clear_interrupt();
    irq.unpend();
    COUNT.load(Relaxed)
}

pub fn load_reset() {
    COUNT.store(0, Relaxed);
    BAD.store(0, Relaxed);
}

pub fn load_missed() -> u32 {
    BAD.load(Relaxed)
}
