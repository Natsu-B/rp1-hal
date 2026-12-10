//! `lab/log-end`: proc1 ends while it holds the UART0 log, in the middle of a message, while
//! proc0's main code is inside its own log call, waiting for it. With the release at a core's
//! end, proc0's call returns and its message comes out whole on a fresh line; without it (the
//! control image), proc0 waits forever. See `lab/log-end/README.md`.
//!
//! UART0, in this order:
//! - `LOG_END_BOOT variant=<variant> epoch=<epoch>` and `LOG_END_GO` (proc0).
//! - [`PREFIX`] (proc1, inside its message, no line end); proc1 then ends without returning.
//! - `P0-DONE` (proc0's contested message), then `LOG_END_RETURN us=<µs> ok=<0|1> entered=<0|1>
//!   p1_state=<state> p1_reason=<reason>`; proc0 then stops with [`SURVIVOR_DONE`].
//!
//! proc1 ends only after proc0's SysTick handler saw proc0's main code inside the contested call:
//! proc0's IN_LOG set while proc1 holds the log and while proc0 has armed the witness, which it
//! does only around `P0-DONE`. That shows entry to the contested call, not an executed wait
//! iteration (IN_LOG is set before the call asks for the lock). Otherwise proc1 stops with
//! [`NO_WITNESS`] after 1 s. proc0 stops with [`NO_HOLDER`] without logging if proc1 never holds
//! the log within 1 s.
//! The status words that Linux reads (`linux-status`) witness the rest without the log: proc1's
//! terminal state and reason name the end, proc0's beat shows that proc0 still runs, and proc0's
//! state tells whether its log call returned.
#![no_std]
#![no_main]

use core::{
    fmt,
    sync::atomic::{
        AtomicU32,
        Ordering::{Acquire, Release},
    },
};
use rp1_hal::{clocks::Clocks, fugit::ExtU32, log, logging, timer::Timer};
use rp1_rt::{Proc0, Proc1, entry, interrupt, send_event, status};

rp1_rt::bind!();

/// What proc1 writes of its message before it ends: one line without its line end.
const PREFIX: &str = "P1-PREFIX-0123456789abcdefghijklmnopqrstuv";
/// proc1's stop code in the default variant: stopped inside its message.
const STOP_IN_MESSAGE: u32 = 0x10e;
/// proc0's stop code once its contested message returned.
const SURVIVOR_DONE: u32 = 0x600d;
/// proc0's stop code when proc1 never started its message.
const NO_HOLDER: u32 = 2;
/// proc1's stop code if its message ever returned (it must not).
const HOLDER_RETURNED: u32 = 3;
/// proc1's stop code when proc0 was not seen inside its log call within 1 s.
const NO_WITNESS: u32 = 4;
/// How long proc0 looks for proc1's terminal record after its call returned.
const RECORD_WAIT_US: u64 = 100_000;

const VARIANT: &str = if cfg!(feature = "handler-panic") {
    "handler-panic"
} else if cfg!(feature = "display-fault") {
    "display-fault"
} else {
    "thread-stop"
};

// One writer each, loads and stores only.
/// proc0 → proc1: take the log.
#[unsafe(link_section = ".shared")]
static GO: AtomicU32 = AtomicU32::new(0);
/// proc1 → proc0: the prefix is out and proc1 holds the log.
#[unsafe(link_section = ".shared")]
static HOLDING: AtomicU32 = AtomicU32::new(0);
/// proc0's SysTick → proc1: proc0's main code is inside the contested log call.
#[unsafe(link_section = ".shared")]
static ENTERED: AtomicU32 = AtomicU32::new(0);
/// proc0's main code → proc0's SysTick: it is in the `P0-DONE` call, the only one witnessed.
static ARMED: AtomicU32 = AtomicU32::new(0);
/// proc1's thread → proc1's SysTick (`handler-panic`): panic now.
static PANIC_NOW: AtomicU32 = AtomicU32::new(0);

fn now_us() -> u64 {
    Timer::new().now().ticks()
}

#[interrupt(proc0)]
fn SysTick() {
    status::beat();
    // proc0's own IN_LOG while it is armed: its main code is inside the `P0-DONE` call, and
    // proc1 holds the log, so that call is contested.
    if ARMED.load(Acquire) != 0
        && HOLDING.load(Acquire) != 0
        && ENTERED.load(Acquire) == 0
        && logging::__in_log()
    {
        ENTERED.store(1, Release);
        send_event();
    }
}

#[interrupt(proc1)]
fn SysTick() {
    if PANIC_NOW.load(Acquire) != 0 {
        panic!("log-end handler panic");
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let epoch = unsafe {
        ((rp1_proto::LINK_START as usize + rp1_proto::status::EPOCH) as *const u32).read_volatile()
    };
    log!("LOG_END_BOOT variant={VARIANT} epoch={epoch}\n").unwrap();
    p.systick.start(&sys.clocks, 1.millis()).unwrap();
    p.proc1.launch(&mut core).unwrap();
    log!("LOG_END_GO\n").unwrap();
    GO.store(1, Release);
    send_event();
    let start = now_us();
    while HOLDING.load(Acquire) == 0 {
        if now_us() - start > 1_000_000 {
            // Not through the log under test: a call here could be the one witnessed.
            status::stop(NO_HOLDER);
        }
    }
    let before = now_us();
    ARMED.store(1, Release);
    let result = log!("P0-DONE\n");
    ARMED.store(0, Release);
    let us = now_us() - before;
    // `finish` gives the claim up before it publishes the record: look for it a while.
    let waited = now_us();
    let record = loop {
        let record = status::terminal(1);
        if record.is_some() || now_us() - waited > RECORD_WAIT_US {
            break record;
        }
    };
    let (state, reason) = record.map_or((None, 0), |t| (Some(t.state), t.reason));
    let _ = log!(
        "LOG_END_RETURN us={us} ok={} entered={} p1_state={state:?} p1_reason={reason}\n",
        u8::from(result.is_ok()),
        ENTERED.load(Acquire)
    );
    status::stop(SURVIVOR_DONE)
}

#[entry(proc1)]
fn main1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    p.systick.start(&clocks, 1.millis()).unwrap();
    while GO.load(Acquire) == 0 {}
    let _ = log!("{}", Holder);
    status::stop(HOLDER_RETURNED)
}

/// proc1's message: the prefix, then the end of proc1 while the log is still held.
struct Holder;
impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PREFIX)?;
        HOLDING.store(1, Release);
        send_event();
        let start = now_us();
        while ENTERED.load(Acquire) == 0 {
            if now_us() - start > 1_000_000 {
                status::stop(NO_WITNESS);
            }
        }
        // proc0's main code is waiting for this message: end inside it.
        end()
    }
}

#[cfg(not(any(feature = "handler-panic", feature = "display-fault")))]
fn end() -> ! {
    status::stop(STOP_IN_MESSAGE)
}

#[cfg(feature = "handler-panic")]
fn end() -> ! {
    // The next SysTick (1 ms) preempts this thread and panics.
    PANIC_NOW.store(1, Release);
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(feature = "display-fault")]
fn end() -> ! {
    // A configurable UsageFault (UNDEFINSTR) in thread mode, inside the message.
    unsafe { core::arch::asm!("udf #0", options(nomem, nostack, noreturn)) }
}
