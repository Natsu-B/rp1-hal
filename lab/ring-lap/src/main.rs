//! The writer of the `lap` ring: proc1 sends self-checking messages into a depth-2 overwrite
//! ring in bursts of 2 to 16 back-to-back sends, each burst followed by a pause of 0 to 63 µs.
//! A burst laps a reader on Linux, whose copy of one message takes far longer than a send; the
//! pauses, about as long as that copy, let the reader finish copies and make a burst start at
//! varying points of one. SysTick preempts the writer every 7 µs and holds it for up to 127 spin
//! iterations, at most about 3.8 µs, stretching a send at varying points between its stores.
//!
//! The message format is `payload.rs` of `ping-client`'s `ring-lap`, which reads the ring; see
//! `lab/ring-lap/README.md`.
#![no_std]
#![no_main]

// The reader's check, `payload::sequence`, is unused here.
#[allow(dead_code)]
#[path = "../../ping-client/src/bin/ring-lap/payload.rs"]
mod payload;

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use payload::{Lap, WORDS, fill};
use rp1_hal::{
    clocks::Clocks,
    fugit::ExtU32,
    log,
    timer::{Timer, WaitTimer},
};
use rp1_link::OpenError;
use rp1_rt::{Proc0, Proc1, entry, interrupt, isram};

rp1_rt::bind!();

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    p.systick.start(&clocks, 7.micros()).unwrap();
    write(p.link, p.wait_timer)
}

/// The state of SysTick's generator (proc1 only, plain loads and stores).
static STALL: AtomicU32 = AtomicU32::new(1);

/// Holds proc1 for 0 to 127 iterations of `subs; yield; bne`: 4 to 6 cycles each on the
/// Cortex-M3 (the taken branch refills the pipeline), so at most 508 to 762 cycles, 2.5 to
/// 3.8 µs at 200 MHz, and about 0.3 to 0.5 of that on average. With entry and return the handler
/// ends well within the 7 µs period, so no tick pends while it runs; it takes about a quarter of
/// proc1 on average.
#[interrupt(proc1)]
fn SysTick() {
    let state = next(STALL.load(Relaxed));
    STALL.store(state, Relaxed);
    for _ in 0..state >> 25 {
        core::hint::spin_loop();
    }
}

/// A full-period LCG (Numerical Recipes).
#[inline(always)]
fn next(state: u32) -> u32 {
    state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// Sends messages 0, 1, 2, … once the link opens: bursts of 2 to 16 (1 to 8 times the depth)
/// back-to-back sends, each followed by a pause of 0 to 63 µs.
#[isram]
fn write(init: rp1::link::Proc1LinkInit, mut timer: WaitTimer) -> ! {
    let mut init = init;
    let mut link = loop {
        match init.try_open() {
            Ok(link) => break link,
            Err(OpenError::NotReady(token)) => init = token,
            Err(_) => panic!("link open failed"),
        }
        timer.delay_until(Timer::new().now() + 1.millis()).unwrap();
    };
    let (mut message, mut seq, mut state): (Lap, u32, u32) = ([0; WORDS], 0, 1);
    loop {
        state = next(state);
        let burst = 2 * (1 + (state >> 29));
        for _ in 0..burst {
            fill(seq, &mut message);
            // An overwrite ring accepts every message. Reset is the only failure.
            link.lap.send(&message).unwrap();
            // Wraps after 2^32 messages, hours into a run; the reader then reports it as backwards.
            seq = seq.wrapping_add(1);
        }
        let pause = (state >> 20) & 63;
        if pause != 0 {
            timer
                .delay_until(Timer::new().now() + pause.micros())
                .unwrap();
        }
    }
}
