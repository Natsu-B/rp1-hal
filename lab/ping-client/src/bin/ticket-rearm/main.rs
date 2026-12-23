//! Waits on `lab/ticket-rearm`'s `up` ring while proc1 spends the wait's ticket with an empty
//! wake, and times when the round's data arrives.
//!
//! ```text
//! ticket-rearm [ROUNDS [DELAY_MS [DEADLINE_MS]]]      (defaults 100, 20, 1000)
//! ```
//!
//! Each round sends `[round, DELAY_MS, 0, 0]` on `go`, then calls `recv` on `up` with a
//! DEADLINE_MS timeout. Proc1 wakes the reader with nothing in the ring (which spends its
//! ticket), waits DELAY_MS and publishes the data message. A reader that arms a fresh ticket
//! when it finds the ring empty under a spent one is woken by the data's pulse, DELAY_MS after
//! the start; one that does not sleeps to the deadline and finds the data in its final scan.
//! The round then reads proc1's report and prints one `TICKET_REARM_ROUND` line with the time,
//! the report and the ring's `WaitStats` deltas; `lab/ticket-rearm/verify.py` judges them.
//!
//! `lab/ticket-rearm/control` builds this file against rp1-linux before the re-arm fix.
use rp1_linux::{Firmware, Status, WaitStats};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};

include!("../../../../ticket-rearm/src/message.rs");
const DATA: u32 = 1;
const REPORT: u32 = 2;
const EMPTY_PULSED: u32 = 1 << 31;
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const REPORT_TIMEOUT: Duration = Duration::from_secs(2);
const USAGE: &str = "usage: ticket-rearm [ROUNDS [DELAY_MS [DEADLINE_MS]]]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("TICKET_REARM_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

fn arguments() -> Result<(u32, u32, u32), String> {
    let mut values = [100, 20, 1000];
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() > values.len() {
        return Err(USAGE.into());
    }
    for (value, arg) in values.iter_mut().zip(&args) {
        *value = arg.parse().ok().filter(|&v| v > 0).ok_or(USAGE)?;
    }
    let [rounds, delay_ms, deadline_ms] = values;
    if delay_ms >= deadline_ms {
        return Err("DELAY_MS must be below DEADLINE_MS".into());
    }
    Ok((rounds, delay_ms, deadline_ms))
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (rounds, delay_ms, deadline_ms) = arguments()?;
    let reader = env!("CARGO_BIN_NAME");
    let fw = Firmware::open()?;
    status("before", &fw.status()?);
    let generation = fw.wait_ready(READY_TIMEOUT)?;
    println!(
        "TICKET_REARM_START reader={reader} generation={generation} rounds={rounds} \
         delay_ms={delay_ms} deadline_ms={deadline_ms}"
    );
    let mut go = fw.ring_tx::<Rearm>("go")?;
    let mut up = fw.ring_rx::<Rearm>("up")?;
    let deadline = Duration::from_millis(deadline_ms.into());
    for round in 1..=rounds {
        let mut stale = 0;
        while up.try_recv()?.is_some() {
            stale += 1;
        }
        let before = up.wait_stats();
        let start = Instant::now();
        go.send(&[round, delay_ms, 0, 0])?;
        let data = up.recv(deadline);
        let elapsed = start.elapsed();
        let report = up.recv(REPORT_TIMEOUT);
        let after = up.wait_stats();
        let data = match data {
            Ok([kind, r, ..]) if kind == DATA && r == round => "ok".to_string(),
            Ok(other) => format!("wrong:{other:?}").replace(' ', ""),
            Err(error) => format!("error:{error}").replace(' ', "_"),
        };
        let report = match report {
            Ok([kind, r, attempts, pulsed]) if kind == REPORT && r == round => format!(
                "report=ok attempts={} empty_pulsed={} data_pulsed={pulsed}",
                attempts & !EMPTY_PULSED,
                u32::from(attempts & EMPTY_PULSED != 0)
            ),
            Ok(other) => format!("report=wrong:{other:?}").replace(' ', ""),
            Err(error) => format!("report=error:{error}").replace(' ', "_"),
        };
        println!(
            "TICKET_REARM_ROUND round={round} stale={stale} data={data} elapsed_us={} {report} {}",
            elapsed.as_micros(),
            deltas(&before, &after)
        );
    }
    println!("TICKET_REARM_END reader={reader} rounds={rounds}");
    status("after", &fw.status()?);
    Ok(())
}

fn deltas(before: &WaitStats, after: &WaitStats) -> String {
    format!(
        "sleeps={} woken={} rechecks={} late={} deadline_checks={}",
        after.sleeps - before.sleeps,
        after.woken - before.woken,
        after.rechecks - before.rechecks,
        after.late - before.late,
        after.deadline_checks - before.deadline_checks
    )
}

fn status(phase: &str, status: &Status) {
    let [proc0, proc1] = &status.cores;
    println!(
        "TICKET_REARM_STATUS phase={phase} shm={:?} pcie={} scmi={} proc0={:?} proc1={:?}",
        status.shm, status.pcie, status.scmi, proc0.state, proc1.state
    );
}
