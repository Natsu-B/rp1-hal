//! SysTick entry at the monitoring reload, and matched IRQ57 deliveries.

use crate::rp1;
use crate::{alarm, clock::*, vectors};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::{clocks::Clocks, fugit::ExtU32, log, systick::SysTick};
use rp1_rt::interrupt::{__primask_free, AlarmIrq, Binding};

const PERIOD_US: u32 = 20_000;
const RELOAD: u32 = 3_999_999;
const TRIALS: u32 = 32;
const LEAD: u32 = 2_000;
const IRQ57: u32 = 1 << (57 - 32);
const ISPR1: usize = 0xe000_e204;
const IABR1: usize = 0xe000_e304;
const IPR: usize = 0xe000_e400;
const SHPR3_TICK: usize = 0xe000_ed23;
const PROC_EVENTS: usize = 0x4000_8008;

static TICK_COUNT: AtomicU32 = AtomicU32::new(0);
static TICK_PHASE: AtomicU32 = AtomicU32::new(0);
static TICK_US: AtomicU32 = AtomicU32::new(0);
static RTT_DELAY: AtomicU32 = AtomicU32::new(0);
static PREEMPTED57: AtomicU32 = AtomicU32::new(0);
static PENDING57: AtomicU32 = AtomicU32::new(0);
static REAL53: AtomicU32 = AtomicU32::new(0);
static REAL57: AtomicU32 = AtomicU32::new(0);

static PROBE57: AtomicU32 = AtomicU32::new(0);
static PROBE57_TAKEN: AtomicU32 = AtomicU32::new(0);
static PROBE57_ENTRY: AtomicU32 = AtomicU32::new(0);
static PROBE57_LIVE: AtomicU32 = AtomicU32::new(0);
static PROBE57_TICK: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn read_byte(address: usize) -> u8 {
    unsafe { (address as *const u8).read_volatile() }
}

#[inline(always)]
fn write_byte(address: usize, value: u8) {
    unsafe { (address as *mut u8).write_volatile(value) }
}

#[inline(always)]
pub fn on_tick() {
    let cvr = read(CVR);
    if RTT_DELAY.load(Relaxed) == 0 {
        tick_stamp(cvr);
    }
    TICK_COUNT.store(TICK_COUNT.load(Relaxed) + 1, Relaxed);
    rp1_rt::send_event();
}

#[inline(always)]
fn tick_stamp(cvr: u32) {
    let us = now();
    // At zero the request has just pended. Reload follows on the next clock.
    let phase = if cvr == 0 { 0 } else { RELOAD - cvr + 1 };
    PREEMPTED57.store(
        PREEMPTED57.load(Relaxed) + u32::from(read(IABR1) & IRQ57 != 0),
        Relaxed,
    );
    PENDING57.store(
        PENDING57.load(Relaxed) + u32::from(read(ISPR1) & IRQ57 != 0),
        Relaxed,
    );
    TICK_PHASE.store(phase, Relaxed);
    TICK_US.store(us, Relaxed);
}

#[rp1_rt::isram]
pub extern "C" fn pcie() {
    REAL53.store(REAL53.load(Relaxed) + 1, Relaxed);
    unsafe { vectors::__rp1_p0_PCIE_OUT() };
}

#[rp1_rt::isram]
pub extern "C" fn scmi() {
    let cvr = read(CVR);
    if PROBE57.load(Relaxed) != 0 {
        let live = u32::from(read(PROC_EVENTS) & 1 != 0);
        PROBE57_ENTRY.store(cvr, Relaxed);
        PROBE57_TICK.store(TICK_COUNT.load(Relaxed), Relaxed);
        PROBE57_LIVE.store(PROBE57_LIVE.load(Relaxed) + live, Relaxed);
        PROBE57_TAKEN.store(PROBE57_TAKEN.load(Relaxed) + 1, Relaxed);
        if live == 0 {
            // A software-only entry must not consume the real server's spurious-entry budget.
            return;
        }
    }
    REAL57.store(REAL57.load(Relaxed) + 1, Relaxed);
    unsafe { vectors::__rp1_p0_PROC_MISC() };
}

fn until(timeout_us: u32, condition: impl Fn() -> bool) -> bool {
    let start = now();
    while !condition() {
        if now().wrapping_sub(start) > timeout_us {
            return false;
        }
    }
    true
}

/// Polling is confined to phase-controlled trials. A lost tick cannot leave PRIMASK set.
#[inline(always)]
pub fn hold_pending() -> bool {
    if !until(100, || read(ICSR) & PENDSTSET != 0) {
        return false;
    }
    let count = TICK_COUNT.load(Relaxed);
    wait_us(11);
    read(ICSR) & PENDSTSET != 0 && TICK_COUNT.load(Relaxed) == count
}

fn near_rollover() {
    assert!(until(PERIOD_US + 1000, || read(CVR) > LEAD));
    assert!(until(PERIOD_US + 1000, || read(CVR) <= LEAD));
}

pub fn measure<const A: u8, const I: u8, const C: u8>(
    systick: &mut SysTick<C>,
    irq: &mut Binding<AlarmIrq<A>, I, C>,
    clocks: &Clocks,
) {
    enum Case {
        Idle,
        Irq(u8),
        Primask,
    }
    let irq_ipr = IPR + usize::from(I);
    let original = read_byte(irq_ipr);
    alarm::hold_mode();
    for (label, case) in [
        ("idle", Case::Idle),
        ("prio0", Case::Irq(0)),
        ("prio1", Case::Irq(1)),
        ("prio2", Case::Irq(2)),
        ("primask", Case::Primask),
    ] {
        stop();
        irq.disable();
        irq.unpend();
        let mut programmed = original;
        if let Case::Irq(priority) = case {
            programmed = rp1_rt::interrupt::priority::encode(priority);
            write_byte(irq_ipr, programmed);
            irq.enable();
        }
        let actual = read_byte(irq_ipr);
        let priority = read_byte(SHPR3_TICK);
        let before53 = REAL53.load(Relaxed);
        let before57 = REAL57.load(Relaxed);
        TICK_COUNT.store(0, Relaxed);
        PREEMPTED57.store(0, Relaxed);
        PENDING57.store(0, Relaxed);
        let setup_us = now();
        systick.start(clocks, PERIOD_US.micros()).unwrap();
        let reload = read(RVR);
        let mut phase_min = u32::MAX;
        let mut phase_max = 0;
        let mut int_min = u32::MAX;
        let mut int_max = 0;
        let mut previous_us = setup_us;
        let mut held = 0;
        for n in 0..TRIALS {
            held += match case {
                Case::Idle => {
                    while TICK_COUNT.load(Relaxed) == n {
                        rp1_rt::wait_for_event();
                    }
                    0
                }
                Case::Irq(_) => {
                    near_rollover();
                    alarm::HELD.store(0, Relaxed);
                    write(0xe000_e200 + (usize::from(I) / 32) * 4, 1 << (I % 32));
                    assert!(until(100, || TICK_COUNT.load(Relaxed) != n));
                    alarm::HELD.load(Relaxed)
                }
                Case::Primask => {
                    near_rollover();
                    let observed = __primask_free(hold_pending);
                    assert!(until(100, || TICK_COUNT.load(Relaxed) != n));
                    u32::from(observed)
                }
            };
            assert_eq!(TICK_COUNT.load(Relaxed), n + 1);
            let phase = TICK_PHASE.load(Relaxed);
            let tick_us = TICK_US.load(Relaxed);
            let interval = tick_us.wrapping_sub(previous_us);
            phase_min = phase_min.min(phase);
            phase_max = phase_max.max(phase);
            int_min = int_min.min(interval);
            int_max = int_max.max(interval);
            previous_us = tick_us;
        }
        stop();
        irq.disable();
        irq.unpend();
        write_byte(irq_ipr, original);
        log!(
            "PM_TICK core={C} row={label} n={} held={held} reload={reload} shpr={priority:#x} ipr={actual:#x} expected={programmed:#x} min={phase_min} max={phase_max} int_min={int_min} int_max={int_max} irq53={} irq57={} active57={} pending57={}\n",
            TICK_COUNT.load(Relaxed),
            REAL53.load(Relaxed).wrapping_sub(before53),
            REAL57.load(Relaxed).wrapping_sub(before57),
            PREEMPTED57.load(Relaxed),
            PENDING57.load(Relaxed),
        ).unwrap();
    }
    alarm::compare_mode();
}

struct Trial {
    delay: u32,
    pending: u32,
    delivered: u32,
    tick: u32,
    live: u32,
}

#[rp1_rt::isram]
fn probe(on: bool) -> Trial {
    stop();
    TICK_COUNT.store(0, Relaxed);
    PROBE57_TAKEN.store(0, Relaxed);
    PROBE57_LIVE.store(0, Relaxed);
    write(RVR, RELOAD);
    write(CVR, 0);
    write(CSR, FREE_RUN | (u32::from(on) << 1));
    near_rollover();
    let (release, pending, preexisting) = __primask_free(|| {
        let preexisting = read(ISPR1) & IRQ57 != 0;
        PROBE57.store(1, Relaxed);
        write(ISPR1, IRQ57);
        assert!(until(100, || read(CVR) > LEAD));
        let pending = u32::from(read(ICSR) & PENDSTSET != 0);
        (read(CVR), pending, u32::from(preexisting))
    });
    assert!(until(100, || PROBE57_TAKEN.load(Relaxed) != 0));
    PROBE57.store(0, Relaxed);
    stop();
    let entry = PROBE57_ENTRY.load(Relaxed);
    assert!(entry != 0 && entry <= release && release <= RELOAD);
    Trial {
        delay: release - entry,
        pending,
        delivered: PROBE57_TAKEN.load(Relaxed),
        tick: PROBE57_TICK.load(Relaxed),
        live: PROBE57_LIVE.load(Relaxed) + preexisting,
    }
}

pub fn irq57() {
    let ipr = read_byte(IPR + 57);
    for i in 0..TRIALS {
        let (off, on) = if i % 2 == 0 {
            (probe(false), probe(true))
        } else {
            let on = probe(true);
            (probe(false), on)
        };
        log!(
            "PM_IRQ57 seq={i} ipr={ipr:#x} off={} on={} pend_off={} pend_on={} taken_off={} taken_on={} tick_off={} tick_on={} live={}\n",
            off.delay, on.delay, off.pending, on.pending, off.delivered, on.delivered,
            off.tick, on.tick, off.live + on.live,
        ).unwrap();
    }
}

/// ALARM1 stays available for the competing workload. Both RTT rows use the same wake source.
pub fn echo_delay(systick: &mut SysTick<1>, clocks: &Clocks) {
    RTT_DELAY.store(1, Relaxed);
    let before = TICK_COUNT.load(Relaxed);
    systick.start(clocks, 2.millis()).unwrap();
    while TICK_COUNT.load(Relaxed) == before {
        rp1_rt::wait_for_event();
    }
    stop();
}
