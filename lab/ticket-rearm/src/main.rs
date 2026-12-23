//! The publisher of `lab/ticket-rearm`: per round, proc1 spends the waiting Linux reader's ticket
//! with an empty wake (the publication without data that `flush` made before the fix), waits the
//! round's delay, then publishes the data message and a report. See `lab/ticket-rearm/README.md`.
//!
//! Messages are `[u32; 4]`:
//! - `go` (Linux -> RP1): `[round, delay_ms, 0, 0]`.
//! - `up` data: `[DATA, round, 0, 0]`.
//! - `up` report: `[REPORT, round, attempts | empty_pulsed << 31, data_pulsed]`: how many empty
//!   wakes it took until one pulsed (a reader was waiting), and whether the data's own wake
//!   pulsed (the reader had armed a fresh ticket after the empty wake).
#![no_std]
#![no_main]

use rp1_hal::{
    clocks::Clocks,
    fugit::ExtU32,
    log,
    timer::{Timer, WaitTimer},
};
use rp1_link::OpenError;
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

// Shared with the Linux reader and the firmware build script.
include!("message.rs");

const DATA: u32 = 1;
const REPORT: u32 = 2;
/// Empty wakes 50 µs apart until one pulses: up to 1 s for the reader to arm.
const MAX_ATTEMPTS: u32 = 20_000;
const EMPTY_PULSED: u32 = 1 << 31;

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
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let _clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    serve(p.link, p.wait_timer)
}

fn delay(timer: &mut WaitTimer, micros: u32) {
    timer
        .delay_until(Timer::new().now() + micros.micros())
        .unwrap();
}

fn serve(init: rp1::link::Proc1LinkInit, mut timer: WaitTimer) -> ! {
    let mut init = init;
    let mut link = loop {
        match init.try_open() {
            Ok(link) => break link,
            Err(OpenError::NotReady(token)) => init = token,
            Err(_) => panic!("link open failed"),
        }
        delay(&mut timer, 1_000);
    };
    loop {
        let Some([round, delay_ms, ..]) = link.go.recv().unwrap() else {
            delay(&mut timer, 100);
            continue;
        };
        // The ring is empty: a wake that pulses spends the ticket of a reader that waits.
        let mut attempts = 0;
        let mut empty = 0;
        while attempts < MAX_ATTEMPTS {
            attempts += 1;
            if link.up.__wake_even_if_consumed().unwrap() {
                empty = EMPTY_PULSED;
                break;
            }
            delay(&mut timer, 50);
        }
        delay(&mut timer, delay_ms.min(10_000) * 1_000);
        // The data's own wake: it pulses only if the reader armed a fresh ticket meanwhile.
        link.up.push(&[DATA, round, 0, 0]).unwrap();
        let data = link.up.__wake_even_if_consumed().unwrap();
        link.up
            .send(&[REPORT, round, attempts | empty, data as u32])
            .unwrap();
    }
}
