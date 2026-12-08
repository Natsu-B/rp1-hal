//! The writer of the `lap` ring: proc1 sends self-checking messages into a depth-2 overwrite
//! ring, in bursts and with pauses of 0 to 127 µs, so that a reader on Linux is lapped often
//! and at varying points of its copy. SysTick preempts the writer every 13 µs and holds it for
//! up to 255 spin iterations, at most about 7.7 µs, stretching a send at varying points between
//! its stores.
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
    p.systick.start(&clocks, 13.micros()).unwrap();
    write(p.link, p.wait_timer)
}

/// The state of SysTick's generator (proc1 only, plain loads and stores).
static STALL: AtomicU32 = AtomicU32::new(1);

/// Holds proc1 for 0 to 255 iterations of `subs; yield; bne`: 4 to 6 cycles each on the
/// Cortex-M3 (the taken branch refills the pipeline), so at most 1,020 to 1,530 cycles, 5.1 to
/// 7.7 µs at 200 MHz. With entry and return the handler ends well within the 13 µs period, so
/// no tick pends while it runs.
#[interrupt(proc1)]
fn SysTick() {
    let state = next(STALL.load(Relaxed));
    STALL.store(state, Relaxed);
    for _ in 0..state >> 24 {
        core::hint::spin_loop();
    }
}

/// A full-period LCG (Numerical Recipes).
#[inline(always)]
fn next(state: u32) -> u32 {
    state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// Sends messages 0, 1, 2, … once the link opens. Half of the sends follow the previous one at
/// once; the others after a pause of 0 to 127 µs.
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
        fill(seq, &mut message);
        // An overwrite ring accepts every message. Reset is the only failure.
        link.lap.send(&message).unwrap();
        state = next(state);
        if state >> 31 == 1 {
            let pause = (state >> 24) & 127;
            timer
                .delay_until(Timer::new().now() + pause.micros())
                .unwrap();
        }
        // Wraps after 2^32 messages, hours into a run; the reader then reports it as backwards.
        seq = seq.wrapping_add(1);
    }
}
