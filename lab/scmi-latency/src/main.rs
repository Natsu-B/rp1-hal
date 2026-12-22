//! Cycle stamps of IRQ57 and of a priority 2 alarm on proc0 while Linux uses SCMI.
//!
//! The wrappers replace the platform vectors at run time, so the measured handler is the
//! product's. `collect.py` drives the batches and drains the records, `analyse.py` reads them.
#![no_std]
#![no_main]

mod cycles;
mod peer;
mod shared;

use lab_support::status_nonce;
#[path = "../../platform-vectors.rs"]
mod vectors;

use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};
use cycles::cycle;
use rp1_hal::{
    log,
    timer::{Alarm, Timer},
};
use rp1_rt::{Proc0, Proc1, entry, interrupt, interrupt::Priority};
use shared::{SHARED, word};
use vectors::{__rp1_p0_PCIE_OUT, __rp1_p0_PROC_MISC};

rp1_rt::bind!();

// Linux writes state and ring tails here. Samples remain in the image.
const CONTROL: usize = rp1_proto::wire::REGION_START;
const CONTROL_WORDS: usize = 3;
fn control(index: usize) -> &'static core::sync::atomic::AtomicU32 {
    // SAFETY: aligned, dedicated words in this fixture's link page.
    unsafe { &*((rp1_proto::LINK_START as usize + CONTROL + index * 4) as *const _) }
}

/// Host command word and the address of [`SHARED`], in the LAB window.
const COMMAND: *mut u32 = (rp1_proto::LINK_START + rp1_proto::lab::slot(0x28) as u32) as *mut u32;
const DESCRIPTOR: *mut u32 =
    (rp1_proto::LINK_START + rp1_proto::lab::slot(0x2c) as u32) as *mut u32;
const RUN: u32 = 0x534c_0100;
const STOP: u32 = 0x534c_0200;
const FINISH: u32 = 0x534c_0300;
const ALARM_MODE: u32 = 0x10;
const PEER_MASK: u32 = 0x0f;

/// The compare time is this far after the IRQ57 entry that arms it.
const DELAY_MIN_US: u32 = 2;
const DELAY_STEPS: u32 = 48;
const CALIBRATIONS: u32 = 256;
/// What proc1 does in the first batch, which covers Linux's clock discovery.
const BOOT_PEER: u32 = if cfg!(feature = "boot-sram") {
    peer::SRAM
} else {
    peer::WFE
};

const SHMEM: usize = rp1_hal::scmi::SHMEM;
/// SYSCFG PROC_EVENTS. The SCMI channel is bit 0.
const PROC_EVENTS: *const u32 = 0x4000_8008 as *const u32;
const ALARM0: *mut u32 = 0x400a_c010 as *mut u32;
const ARMED: *mut u32 = 0x400a_c020 as *mut u32;
const IABR1: *const u32 = 0xe000_e304 as *const u32;
const IRQ57_ACTIVE: u32 = 1 << (57 - 32);

// Proc0's DSRAM. The stored handlers and the proc0 thread are the only users.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALARMS: AtomicBool = AtomicBool::new(false);
static ALARM_PENDING: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicU32 = AtomicU32::new(0);
static ENTRIES53: AtomicU32 = AtomicU32::new(0);
static ENTRIES57: AtomicU32 = AtomicU32::new(0);
static ENTRIES_ALARM: AtomicU32 = AtomicU32::new(0);
static BUSY57: AtomicU32 = AtomicU32::new(0);
static ARMS: AtomicU32 = AtomicU32::new(0);
static mut ALARM: MaybeUninit<Alarm<0>> = MaybeUninit::uninit();

#[inline(always)]
fn now() -> u32 {
    Timer::new().now_32().ticks()
}

/// Single-writer counter in this core's DSRAM. Returns the value before the increment.
#[inline(always)]
fn bump(counter: &AtomicU32) -> u32 {
    let value = counter.load(Relaxed);
    counter.store(value.wrapping_add(1), Relaxed);
    value
}

/// The bracket of every IRQ57 span, also around an empty handler for the stamp cost.
#[inline(always)]
fn span(handler: unsafe extern "C" fn()) -> (u32, u32) {
    let enter = cycle();
    // The vectors below are the product's handlers, and the empty one has no precondition.
    unsafe { handler() };
    (enter, cycle())
}

#[rp1_rt::isram]
extern "C" fn empty() {
    unsafe { core::arch::asm!("", options(nomem, nostack, preserves_flags)) };
}

#[rp1_rt::isram]
extern "C" fn pcie() {
    bump(&ENTRIES53);
    unsafe { __rp1_p0_PCIE_OUT() };
}

#[rp1_rt::isram]
extern "C" fn scmi() {
    let seq = bump(&ENTRIES57);
    // Linux leaves the request alone until the handler sets FREE. It clears FREE before it
    // writes the request, so the event decides together with it, as in the handler.
    let shmem = |index: usize| unsafe { ((SHMEM + 4 * index) as *const u32).read_volatile() };
    let busy = unsafe { PROC_EVENTS.read_volatile() } & 1 != 0 && shmem(1) & 1 == 0;
    BUSY57.store(BUSY57.load(Relaxed) + u32::from(busy), Relaxed);
    if !ACTIVE.load(Relaxed) {
        unsafe { __rp1_p0_PROC_MISC() };
        return;
    }
    let request = if busy { declared(shmem) } else { [0; 3] };
    let delay = arm(seq);
    let tick = Timer::new().now().ticks();
    let (alarms, resets) = (ENTRIES_ALARM.load(Relaxed), ENTRIES53.load(Relaxed));
    let (enter, exit) = span(__rp1_p0_PROC_MISC);
    let alarms = ENTRIES_ALARM.load(Relaxed).wrapping_sub(alarms) & 0xff;
    let resets = ENTRIES53.load(Relaxed).wrapping_sub(resets) & 0xff;
    // Saturation keeps a long interval from looking short after the low timer word wraps.
    let elapsed = Timer::new()
        .now()
        .ticks()
        .checked_sub(tick)
        .and_then(|us| u32::try_from(us).ok())
        .unwrap_or(u32::MAX);
    let flags = u32::from(busy) | (alarms << 8) | (resets << 16) | (delay << 24);
    let more = SHARED.requests.push([
        seq,
        request[0],
        request[1],
        request[2],
        flags,
        enter,
        exit,
        tick as u32,
        elapsed,
    ]);
    if !more {
        ACTIVE.store(false, Relaxed);
    }
}

/// The header and the first two arguments of the waiting request, as far as its LENGTH
/// covers them. The rest may be a former response or words Linux is still writing.
#[inline(always)]
fn declared(shmem: impl Fn(usize) -> u32) -> [u32; 3] {
    // LENGTH counts the header and the arguments, four bytes each.
    let length = shmem(5) as usize;
    let mut words = [0; 3];
    for (i, word) in words.iter_mut().enumerate() {
        if length >= 4 * (i + 1) {
            *word = shmem(6 + i);
        }
    }
    words
}

/// Arms the priority 2 alarm inside this IRQ57 entry. Returns the delay, 0 if it did not.
#[inline(always)]
fn arm(seq: u32) -> u32 {
    if !ALARMS.load(Relaxed) || ALARM_PENDING.load(Relaxed) {
        return 0;
    }
    let delay = DELAY_MIN_US + seq % DELAY_STEPS;
    let target = now().wrapping_add(delay);
    TARGET.store(target, Relaxed);
    ALARM_PENDING.store(true, Relaxed);
    bump(&ARMS);
    // The fixture owns ALARM0 and its handler has already run for the previous compare.
    unsafe { ALARM0.write_volatile(target) };
    delay
}

#[interrupt(proc0)]
fn TIMER_0() {
    let enter = cycle();
    // The active bit stays set while IRQ57 is preempted. It is clear for a thread entry and
    // for an alarm taken before IRQ57 starts.
    let nested = unsafe { IABR1.read_volatile() } & IRQ57_ACTIVE != 0;
    // Proc0 stores the alarm before it enables this line and then leaves it to this handler.
    unsafe { (*(&raw mut ALARM)).assume_init_mut() }.clear_interrupt();
    ALARM_PENDING.store(false, Relaxed);
    bump(&ENTRIES_ALARM);
    if ACTIVE.load(Relaxed) {
        let seq = ENTRIES57.load(Relaxed).wrapping_sub(1) & 0x7fff_ffff;
        let exit = cycle();
        // The tick after the exit stamp bounds both stamps, so a late entry keeps its lap.
        let more = SHARED.alarms.push([
            seq | (u32::from(nested) << 31),
            TARGET.load(Relaxed),
            enter,
            exit,
            now(),
        ]);
        if !more {
            ACTIVE.store(false, Relaxed);
        }
    }
}

fn inventory() {
    let enabled = [0xe000_e100usize, 0xe000_e104]
        .map(|address| unsafe { (address as *const u32).read_volatile() });
    assert_eq!(enabled[0], 1 << 26, "unstamped enabled IRQs");
    assert_eq!(enabled[1] & !(1 << 21 | IRQ57_ACTIVE), 0);
    for irq in [26usize, 53, 57] {
        let priority = unsafe { (0xe000_e400 as *const u8).add(irq).read_volatile() } >> 5;
        let on = (enabled[irq / 32] >> (irq % 32)) & 1;
        log!("SCMI_LAT_IRQ irq={irq} priority={priority} enabled={on}\n").unwrap();
    }
}

#[rp1_rt::isram]
fn calibrate() {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..CALIBRATIONS {
        let (enter, exit) = rp1_rt::interrupt::__primask_free(|| span(empty));
        let cost = exit.wrapping_sub(enter) & cycles::MASK;
        min = min.min(cost);
        max = max.max(cost);
    }
    SHARED.set(word::STAMP_MIN, min);
    SHARED.set(word::STAMP_MAX, max);
}

fn command() -> u32 {
    unsafe { COMMAND.read_volatile() }
}

/// The proc0 thread during a batch: ISRAM and DSRAM only, except one command read per pass.
#[rp1_rt::isram]
fn run_batch() {
    while command() != STOP {
        for _ in 0..1024 {
            if !ACTIVE.load(Relaxed) {
                return;
            }
            unsafe { core::arch::asm!("nop", options(nomem, nostack, preserves_flags)) };
        }
    }
}

fn batch(sequence: u32, mode: u32, peer: u32) {
    peer::select(peer);
    SHARED.set(word::MODE, u32::from(mode != 0));
    SHARED.set(word::PEER, peer);
    SHARED.set(word::BATCH, sequence);
    let begin = cycles::edge();
    SHARED.edge(word::EDGE_BEGIN, begin);
    let begin = widen(begin.tick);
    ALARMS.store(mode != 0, Relaxed);
    control(0).store(shared::RUNNING, core::sync::atomic::Ordering::Relaxed);
    ACTIVE.store(true, Relaxed);
    run_batch();
    ACTIVE.store(false, Relaxed);
    ALARMS.store(false, Relaxed);
    let stopped = now();
    while ALARM_PENDING.load(Relaxed) {
        if now().wrapping_sub(stopped) > 1_000 {
            SHARED.set(word::MISSED, SHARED.get(word::MISSED) + 1);
            unsafe { ARMED.write_volatile(1) };
            ALARM_PENDING.store(false, Relaxed);
        }
    }
    let end = cycles::edge();
    SHARED.edge(word::EDGE_END, end);
    let length = u32::try_from(widen(end.tick) - begin).unwrap_or(u32::MAX);
    SHARED.set(word::LENGTH_US, length);
    publish_counters();
    unsafe { COMMAND.write_volatile(0) };
    control(0).store(shared::STOPPED, core::sync::atomic::Ordering::Release);
}

/// The 64-bit timer value of `tick`, a low word read moments ago. The low words alone wrap
/// within a long batch.
fn widen(tick: u32) -> u64 {
    let now = Timer::new().now().ticks();
    now - u64::from((now as u32).wrapping_sub(tick))
}

/// Copies proc0's DSRAM counters to shared SRAM, where proc1 and Linux read them. One snapshot:
/// the product's request count and the wrapper's must agree.
fn publish_counters() {
    rp1_rt::interrupt::__primask_free(|| {
        let requests = match rp1_hal::scmi::scmi_state() {
            rp1_hal::scmi::ScmiState::Serving { requests } => u32::from(requests),
            _ => u32::MAX,
        };
        for (index, value) in [
            (word::ENTRIES57, ENTRIES57.load(Relaxed)),
            (word::BUSY57, BUSY57.load(Relaxed)),
            (word::REQUESTS, requests),
            (word::ENTRIES53, ENTRIES53.load(Relaxed)),
            (word::ENTRIES_ALARM, ENTRIES_ALARM.load(Relaxed)),
            (word::ARMS, ARMS.load(Relaxed)),
        ] {
            SHARED.set(index, value);
        }
    });
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap_or_else(|_| {
            let _ = log!("PLAT_INIT ok=0\n");
            panic!("platform init failed")
        });
    cycles::init();
    for index in 0..CONTROL_WORDS {
        control(index).store(0, core::sync::atomic::Ordering::Relaxed);
    }
    SHARED.describe();
    let nonce = status_nonce::publish(&sys.report);
    unsafe {
        COMMAND.write_volatile(0);
        let desc = (rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x34)) as *mut u32;
        desc.write_volatile(CONTROL as u32);
        desc.add(1).write_volatile((CONTROL_WORDS * 4) as u32);
        rp1_proto::barrier();
        DESCRIPTOR.write_volatile(&raw const SHARED as u32);
    }
    rp1_proto::barrier();
    calibrate();
    let mut alarm = p.TIMER_ALARM0;
    alarm.clear_interrupt();
    alarm.enable_interrupt();
    unsafe { (&raw mut ALARM).write(MaybeUninit::new(alarm)) };
    p.irq.TIMER_0.set_priority(Priority::control::<2>());
    p.irq.TIMER_0.enable();
    vectors::install(pcie, scmi);
    p.proc1.launch(&mut core).unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    inventory();
    log!(
        "SCMI_LAT_READY nonce={nonce:08x} boot_peer={BOOT_PEER} stamp_min={} stamp_max={}\n",
        SHARED.get(word::STAMP_MIN),
        SHARED.get(word::STAMP_MAX)
    )
    .unwrap();
    // The first batch covers Linux's clock discovery.
    let mut sequence = 0;
    batch(sequence, 0, BOOT_PEER);
    loop {
        match command() {
            FINISH => break,
            run if run & !(ALARM_MODE | PEER_MASK) == RUN => {
                sequence += 1;
                unsafe { COMMAND.write_volatile(0) };
                batch(sequence, run & ALARM_MODE, run & PEER_MASK);
            }
            _ => core::hint::spin_loop(),
        }
    }
    publish_counters();
    report(0);
    peer::select(peer::REPORT);
    log!("SCMI_LAT_END nonce={nonce:08x} batches={}\n", sequence + 1).unwrap();
    control(0).store(shared::DONE, core::sync::atomic::Ordering::Release);
    loop {
        rp1_rt::wait_for_event();
    }
}

/// The shared counters as this core reads them.
#[rp1_rt::cold]
fn report(core: u8) {
    let get = |index| SHARED.get(index);
    log!(
        "SCMI_LAT_SHARED core={core} entries57={} busy57={} requests={} entries53={} alarms={} arms={} missed={} lost57={} lost_alarm={}\n",
        get(word::ENTRIES57),
        get(word::BUSY57),
        get(word::REQUESTS),
        get(word::ENTRIES53),
        get(word::ENTRIES_ALARM),
        get(word::ARMS),
        get(word::MISSED),
        SHARED.requests.lost(),
        SHARED.alarms.lost(),
    )
    .unwrap();
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    peer::run(|| report(1))
}
