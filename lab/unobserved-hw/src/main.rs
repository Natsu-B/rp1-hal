//! The waiter of `lab/unobserved-hw`: per round, proc1 enters one of the waits whose spent-ticket
//! re-arm main covers only by host tests, while Linux spends the wait's ticket with a lab hook
//! and publishes for real 20 ms later. See `lab/unobserved-hw/README.md`.
//!
//! Only product API is used here, so `build-control.sh` builds this file against the commits
//! before each fix. Messages are `[u32; 4]`:
//! - `go` (Linux -> RP1): `[scenario, round, deadline_ms, 0]`.
//! - `report` (RP1 -> Linux): `[READY, round, 0, 0]` just before the wait, then
//!   `[REPORT, round, scenario | outcome << 8 | served << 16 | setup << 24, elapsed_us]`:
//!   the wait's outcome and its duration from just before READY, the replies `respond` published
//!   in setup, and the setup's own outcome (scenario 1: its short empty wait, which must time
//!   out; scenarios 2 and 3: `OK` once `respond` is idle).
//!
//! Scenarios:
//! 1. `RingRx::wait` on the empty IRQ ring `dn`.
//! 2. `wait_any` on channel `ch` after `respond` found no request and armed its receive ticket.
//! 3. `wait_any` on `ch` after `respond` filled the reply ring (Linux queued four requests) and
//!    armed reply credit; `served` counts the replies `respond` published first.
#![no_std]
#![no_main]

use rp1_hal::{
    clocks::Clocks,
    fugit::ExtU32,
    log,
    timer::{self, Deadline, Timer, WaitContext},
};
use rp1_link::{Error, OpenUntilError, Progress, WaitError, Waitable};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

// Shared with the Linux reader and the firmware build script.
include!("message.rs");

const READY: u32 = 1;
const REPORT: u32 = 2;
const OK: u32 = 0;
const TIMEOUT: u32 = 1;
const NOTIFY_LOST: u32 = 2;
const OTHER: u32 = 3;
const BAD_SCENARIO: u32 = 4;
const SETUP: u32 = 5;
const MAX_DEADLINE_MS: u32 = 10_000;
/// proc1's stop reasons (`linux-status`, and the driver's error): the link open was rejected,
/// proc0 ended before the link started, the open could not wait, a report could not be sent,
/// `go` could not be read.
const STOP_OPEN_REJECTED: u32 = 0x5e01;
const STOP_PROC0_DOWN: u32 = 0x5e02;
const STOP_OPEN_WAIT: u32 = 0x5e03;
const STOP_REPORT: u32 = 0x5e04;
const STOP_GO: u32 = 0x5e05;
/// The setup wait of scenario 1.
const RETIRE: timer::Duration = timer::Duration::from_ticks(1_000);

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
    let _clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    let mut context = p.wait_timer.thread_context().unwrap();
    // Linux may open the link any time after boot (on an NFS root, about 50 s after RP1
    // started): `open` sleeps until proc0 publishes the startup result, with no time limit.
    // An open that fails stops proc1 with a reason Linux reads in its status.
    let link = match p.link.open(&mut p.irq.IO_BANK0) {
        Ok(link) => link,
        Err(OpenUntilError::Proc0Down { .. }) => rp1_rt::status::stop(STOP_PROC0_DOWN),
        Err(OpenUntilError::Wait(_)) => rp1_rt::status::stop(STOP_OPEN_WAIT),
        Err(_) => rp1_rt::status::stop(STOP_OPEN_REJECTED),
    };
    serve(link, &mut context)
}

/// Send `message` on `report`, waiting while the ring is full: a driver that stopped mid-round
/// leaves its messages there until the next run drains them.
fn report(link: &mut rp1::link::Proc1Link, context: &mut WaitContext<'_>, message: &Round) {
    loop {
        match link.report.send(message) {
            Ok(()) => return,
            Err(Error::Full) => {
                let _ = context.delay(100.micros());
            }
            Err(_) => rp1_rt::status::stop(STOP_REPORT),
        }
    }
}

fn outcome<T>(result: Result<T, WaitError>) -> u32 {
    match result {
        Ok(_) => OK,
        Err(WaitError::Timer(timer::Error::Timeout)) => TIMEOUT,
        Err(WaitError::NotifyLost) => NOTIFY_LOST,
        Err(_) => OTHER,
    }
}

/// Serve `ch` until it is idle, counting the replies.
fn respond_until_idle(ch: &mut rp1::link::Ch) -> Option<u32> {
    let mut served = 0;
    loop {
        match ch.respond(8, |request: Round| {
            served += 1;
            request
        }) {
            Ok(Progress::Idle) => return Some(served),
            Ok(Progress::More) => {}
            Err(_) => return None,
        }
    }
}

fn serve(mut link: rp1::link::Proc1Link, context: &mut WaitContext<'_>) -> ! {
    loop {
        // Each driver run is one scenario; runs may come minutes apart, in any order.
        let [scenario, round, deadline_ms, _] = match link.go.recv() {
            Ok(Some(go)) => go,
            Ok(None) => continue,
            Err(_) => rp1_rt::status::stop(STOP_GO),
        };
        // Setup, before READY. Scenario 1: a short empty wait replaces and then cancels any
        // ticket armed earlier (at open or by a previous round), so the hook can spend only
        // the ticket the measured wait arms; it must time out. Scenarios 2 and 3: `respond`
        // until idle arms the service's receive ticket, or, with the reply ring full, its
        // reply credit.
        let (setup, served) = match scenario {
            1 => (
                outcome(link.dn.wait(context, Deadline::after(RETIRE).unwrap())),
                Some(0),
            ),
            2 | 3 => match respond_until_idle(&mut link.ch) {
                Some(served) => (OK, Some(served)),
                None => (SETUP, None),
            },
            _ => (BAD_SCENARIO, None),
        };
        let start = Timer::new().now();
        let end = Deadline::at(start + (deadline_ms.min(MAX_DEADLINE_MS) * 1_000).micros());
        report(&mut link, context, &[READY, round, 0, 0]);
        let result = match (scenario, setup, served) {
            (_, _, None) => SETUP,
            (1, TIMEOUT, _) => outcome(link.dn.wait(context, end)),
            (2 | 3, OK, _) => outcome(rp1_link::wait_any(
                context,
                end,
                &mut [&mut link.ch as &mut dyn Waitable],
            )),
            _ => SETUP,
        };
        let elapsed = (Timer::new().now() - start).to_micros() as u32;
        // Take what Linux published so the next round starts empty.
        match scenario {
            1 => while let Ok(Some(_)) = link.dn.recv() {},
            _ => {
                let _ = respond_until_idle(&mut link.ch);
            }
        }
        let code = scenario | result << 8 | served.unwrap_or(0) << 16 | setup << 24;
        report(&mut link, context, &[REPORT, round, code, elapsed]);
    }
}
