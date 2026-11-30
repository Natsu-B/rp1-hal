//! Reads what proc1 sees of IRQ57 and its gate, one step per host command.
//!
//! Nothing in this image's own code writes the gate or enables IRQ57 on proc1. Its only writes to
//! proc1's interrupt controller clear IRQ57's pending bit. Platform init opens the gate from
//! proc0, as in every image.
#![no_std]
#![no_main]

#[path = "../../status-nonce.rs"]
mod status_nonce;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{log, platform, timer::Timer};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

/// Host command word in the lab words of the link page: `STEP | n` runs step n, in order.
const COMMAND: *mut u32 = (rp1_proto::LINK_START + 0x28) as *mut u32;
const STEP: u32 = 0x4750_5200;
const STEPS: u32 = 5;
const STALL_US: u32 = 200_000;

const GATE: *const u32 = 0xf800_0008 as *const u32;
const PROC_EVENTS: *const u32 = 0x4000_8008 as *const u32;
const ISER0: *const u32 = 0xe000_e100 as *const u32;
const ISER1: *const u32 = 0xe000_e104 as *const u32;
const ISPR1: *const u32 = 0xe000_e204 as *const u32;
const ICPR1: *mut u32 = 0xe000_e284 as *mut u32;
const IRQ57: u32 = 1 << (57 - 32);

/// Accesses of proc1, in the order it makes them.
#[derive(Clone, Copy)]
enum Access {
    Iser0,
    Iser1,
    PendingBefore,
    ClearPending,
    PendingCleared,
    Gate,
    PendingIdle,
    PendingLoaded,
}
const ACCESSES: usize = 8;

/// Proc1 marks an access here before it makes it, and stores the value after. A core that stops
/// answering leaves the mark.
#[unsafe(link_section = ".shared")]
static STARTED: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static DONE: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static VALUES: [AtomicU32; ACCESSES] = [const { AtomicU32::new(0) }; ACCESSES];
#[unsafe(link_section = ".shared")]
static REQUEST: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RESPONSE: AtomicU32 = AtomicU32::new(0);

fn now() -> u32 {
    Timer::new().now_32().ticks()
}

fn read(register: *const u32) -> u32 {
    // Registers of this core, and PROC_EVENTS and the gate, which proc0 reads in every image.
    unsafe { register.read_volatile() }
}

fn access(which: Access, run: impl FnOnce() -> u32) {
    let bit = 1 << which as u32;
    STARTED.store(STARTED.load(Relaxed) | bit, Release);
    rp1_proto::barrier();
    let value = run();
    rp1_proto::barrier();
    VALUES[which as usize].store(value, Relaxed);
    DONE.store(DONE.load(Relaxed) | bit, Release);
}

fn value(which: Access) -> u32 {
    VALUES[which as usize].load(Relaxed)
}

/// Proc1's part of a step.
fn run_step(step: u32) {
    match step {
        1 => {
            access(Access::Iser0, || read(ISER0));
            access(Access::Iser1, || read(ISER1));
            access(Access::PendingBefore, || read(ISPR1));
            // Only a core with every line disabled goes on.
            if value(Access::Iser0) | value(Access::Iser1) == 0 {
                access(Access::ClearPending, || {
                    unsafe { ICPR1.write_volatile(IRQ57) };
                    IRQ57
                });
                access(Access::PendingCleared, || read(ISPR1));
            }
        }
        2 => access(Access::Gate, || read(GATE)),
        3 => access(Access::PendingIdle, || read(ISPR1)),
        4 => access(Access::PendingLoaded, || read(ISPR1)),
        _ => {}
    }
}

fn requests() -> u32 {
    match platform::scmi_state() {
        platform::ScmiState::Serving { requests } => requests.into(),
        _ => u32::MAX,
    }
}

/// Has proc1 run `step`. False if it does not answer.
fn proc1(step: u32) -> bool {
    REQUEST.store(step, Release);
    rp1_rt::send_event();
    let start = now();
    while RESPONSE.load(Acquire) != step {
        if now().wrapping_sub(start) > STALL_US {
            return false;
        }
    }
    true
}

fn report(step: u32) {
    let shown = |which| value(which);
    log!("GATE_DONE step=R{step} requests={}", requests()).unwrap();
    match step {
        0 => log!(
            " p0_gate=0x{:x} p0_iser1=0x{:x} p0_ispr1=0x{:x} p0_events=0x{:x}",
            read(GATE),
            read(ISER1),
            read(ISPR1),
            read(PROC_EVENTS)
        ),
        1 => log!(
            " p1_iser0=0x{:x} p1_iser1=0x{:x} p1_ispr1_before=0x{:x} p1_ispr1_cleared=0x{:x}",
            shown(Access::Iser0),
            shown(Access::Iser1),
            shown(Access::PendingBefore),
            shown(Access::PendingCleared)
        ),
        2 => log!(
            " p1_gate=0x{:x} p0_gate=0x{:x}",
            shown(Access::Gate),
            read(GATE)
        ),
        3 => log!(" p1_ispr1=0x{:x}", shown(Access::PendingIdle)),
        _ => log!(
            " p1_ispr1=0x{:x} p0_gate=0x{:x}",
            shown(Access::PendingLoaded),
            read(GATE)
        ),
    }
    .unwrap();
    log!(
        " started=0x{:x} done=0x{:x}\n",
        STARTED.load(Acquire),
        DONE.load(Acquire)
    )
    .unwrap();
}

fn wait_for(step: u32) {
    while unsafe { COMMAND.read_volatile() } != STEP | step {
        core::hint::spin_loop();
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::init(&mut core, p.platform).unwrap_or_else(|_| {
        let _ = log!("PLAT_INIT ok=0\n");
        panic!("platform init failed")
    });
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    unsafe { COMMAND.write_volatile(0) };
    rp1_proto::barrier();
    let nonce = status_nonce::publish(&sys.report);
    p.proc1.launch(&mut core).unwrap();
    log!("GATE_READY nonce={nonce:08x} steps={STEPS}\n").unwrap();
    let mut complete = true;
    for step in 0..STEPS {
        wait_for(step);
        // The line leaves before proc1 makes an access.
        log!("GATE_BEGIN step=R{step}\n").unwrap();
        if step > 0 && !proc1(step) {
            log!(
                "GATE_STALL step=R{step} requests={} started=0x{:x} done=0x{:x}\n",
                requests(),
                STARTED.load(Acquire),
                DONE.load(Acquire)
            )
            .unwrap();
            complete = false;
            break;
        }
        report(step);
        if step == 1 && value(Access::Iser0) | value(Access::Iser1) != 0 {
            complete = false;
            break;
        }
    }
    let result = if complete { "COMPLETE" } else { "ABORTED" };
    log!(
        "GATE_END nonce={nonce:08x} requests={} result={result}\n",
        requests()
    )
    .unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    let mut last = 0;
    loop {
        let step = REQUEST.load(Acquire);
        if step == last {
            rp1_rt::wait_for_event();
            continue;
        }
        last = step;
        run_step(step);
        RESPONSE.store(step, Release);
    }
}
