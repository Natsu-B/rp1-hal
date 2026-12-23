//! Drives `lab/unobserved-hw`: per round, proc1 enters a wait, this client spends the wait's
//! ticket with a `test-hooks` lab hook, then publishes for real DELAY_MS later and reads how
//! long the wait took.
//!
//! ```text
//! unobserved-hw SCENARIO [ROUNDS [DELAY_MS [DEADLINE_MS]]]      (defaults 100, 20, 1000)
//! ```
//!
//! SCENARIO:
//! - `1` (`rx-wait`): proc1's `RingRx::wait` on `dn`. Spend: `RingTx::__wake_without_data`;
//!   publication: a send on `dn`.
//! - `2` (`any-rx`): proc1's `wait_any` on `ch` with its request ticket armed. Spend:
//!   `__wake_without_data` on `ch`'s request ring; publication: a request.
//! - `3` (`any-credit`): four requests fill `ch`'s reply ring first, so proc1's `wait_any`
//!   waits on reply credit. Spend: `RingRx::__publish_credit_now` on the reply ring while it
//!   is still full; publication: one reply taken, whose credit should ring.
//!
//! Per round: send `go`, wait for proc1's READY (it is about to wait; READY does not show it
//! sleeps yet), let it settle 1 ms, call the spend hook every 50 µs until it rings (it rings
//! only for an armed ticket it has not published yet) or a quarter of DEADLINE_MS has passed
//! since `go`, then sleep DELAY_MS, make the publication and record whether it rang, read
//! proc1's report and print one `UNOBSERVED_HW_ROUND` line with the times since `go` of READY,
//! the spend and the publication. Without a spend nothing is published. A wait that re-arms
//! the spent ticket is woken by the publication (`elapsed` about DELAY_MS + 1 ms); one that
//! does not sleeps to DEADLINE_MS. `lab/unobserved-hw/verify.py` judges the lines.
use rp1_linux::{CoreState, Firmware, Status};
use std::{
    process::ExitCode,
    thread::sleep,
    time::{Duration, Instant},
};

include!("../../../../unobserved-hw/src/message.rs");
const READY: u32 = 1;
const REPORT: u32 = 2;
const DATA: u32 = 0xda7a;
const DEPTH: u32 = 4;
const SETTLE: Duration = Duration::from_millis(1);
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const USAGE: &str = "usage: unobserved-hw SCENARIO(1|2|3) [ROUNDS [DELAY_MS [DEADLINE_MS]]]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("UNOBSERVED_HW_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

fn arguments() -> Result<[u32; 4], String> {
    let mut values = [0, 100, 20, 1000];
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args.len() > values.len() {
        return Err(USAGE.into());
    }
    for (value, arg) in values.iter_mut().zip(&args) {
        *value = arg.parse().ok().filter(|&v| v > 0).ok_or(USAGE)?;
    }
    if !(1..=3).contains(&values[0]) {
        return Err(USAGE.into());
    }
    if values[2] >= values[3] {
        return Err("DELAY_MS must be below DEADLINE_MS".into());
    }
    Ok(values)
}

fn outcome(code: u32) -> &'static str {
    match code {
        0 => "ok",
        1 => "timeout",
        2 => "notify_lost",
        3 => "error",
        4 => "bad_scenario",
        5 => "setup_failed",
        _ => "unknown",
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let [scenario, rounds, delay_ms, deadline_ms] = arguments()?;
    let fw = Firmware::open()?;
    status("before", &fw.status()?);
    // A failed open stops proc1 with a reason (lab/unobserved-hw/src/main.rs); a panic records
    // its file and line. Both are in the error.
    let generation = fw
        .wait_ready(READY_TIMEOUT)
        .map_err(|error| match fw.status() {
            Ok(now) => format!("{error}; {}", terminal(&now)),
            Err(status_error) => format!("{error}; status: {status_error}"),
        })?;
    println!(
        "UNOBSERVED_HW_START scenario={scenario} generation={generation} rounds={rounds} \
         delay_ms={delay_ms} deadline_ms={deadline_ms}"
    );
    let mut go = fw.ring_tx::<Round>("go")?;
    let mut report = fw.ring_rx::<Round>("report")?;
    let mut dn = fw.ring_tx::<Round>("dn")?;
    let (mut requests, mut replies) = fw.channel::<Round, Round>("ch")?.split();
    let delay = Duration::from_millis(delay_ms.into());
    for round in 1..=rounds {
        let mut stale = 0;
        while report.try_recv()?.is_some() || replies.try_recv()?.is_some() {
            stale += 1;
        }
        if scenario == 3 {
            for n in 0..DEPTH {
                requests.send(&[DATA, round, n, 0])?;
            }
        }
        // Times below are from just before `go`: proc1 cannot start its round earlier, so each
        // is an upper bound on the same moment measured from proc1's start.
        let go_sent = Instant::now();
        go.send(&[scenario, round, deadline_ms, 0])?;
        let ready = report.recv(STEP_TIMEOUT)?;
        let ready_us = go_sent.elapsed().as_micros();
        if ready[..2] != [READY, round] {
            return Err(format!("round {round}: expected READY, got {ready:?}").into());
        }
        sleep(SETTLE);
        // Spend only within the first quarter of the deadline, so the publication that follows
        // lands well inside proc1's wait.
        let cutoff = Duration::from_millis(u64::from(deadline_ms) / 4);
        let mut attempts = 0;
        let mut spent = false;
        while !spent && go_sent.elapsed() < cutoff {
            attempts += 1;
            spent = match scenario {
                1 => dn.__wake_without_data()?,
                2 => requests.__wake_without_data()?,
                _ => replies.__publish_credit_now()?,
            };
            if !spent {
                sleep(Duration::from_micros(50));
            }
        }
        let spend_us = if spent {
            go_sent.elapsed().as_micros()
        } else {
            0
        };
        // Without a spend the round did not set up its scenario: publish nothing, so proc1's
        // wait times out with nothing to take and the round leaves no work behind.
        let (rang, publish_us) = if spent {
            sleep(delay);
            let rang = match scenario {
                1 => dn.__send_reporting_wake(&[DATA, round, 0, 0])?,
                2 => requests.__send_reporting_wake(&[DATA, round, 0, 0])?,
                _ => match replies.__try_recv_reporting_credit()? {
                    (Some(_), rang) => rang,
                    (None, _) => return Err(format!("round {round}: no reply to take").into()),
                },
            };
            (rang, go_sent.elapsed().as_micros())
        } else {
            (false, 0)
        };
        let deadline = Duration::from_millis(deadline_ms.into()) + STEP_TIMEOUT;
        let start = Instant::now();
        let [kind, r, code, elapsed_us] = report.recv(deadline)?;
        if [kind, r] != [REPORT, round] {
            return Err(
                format!("round {round}: expected REPORT, got {:?}", [kind, r, code]).into(),
            );
        }
        println!(
            "UNOBSERVED_HW_ROUND round={round} stale={stale} ready_us={ready_us} spent={} \
             attempts={attempts} spend_us={spend_us} published={} published_rang={} \
             publish_us={publish_us} scenario={} setup={} served={} outcome={} \
             elapsed_us={elapsed_us} report_wait_us={}",
            u32::from(spent),
            u32::from(spent),
            u32::from(rang),
            code & 0xff,
            outcome(code >> 24),
            code >> 16 & 0xff,
            outcome(code >> 8 & 0xff),
            start.elapsed().as_micros()
        );
    }
    println!("UNOBSERVED_HW_END scenario={scenario} rounds={rounds}");
    status("after", &fw.status()?);
    Ok(())
}

/// The cores that are not running, with their reason, line and file.
fn terminal(status: &Status) -> String {
    let ended: Vec<_> = status
        .cores
        .iter()
        .enumerate()
        .filter(|(_, core)| core.state != CoreState::Running)
        .map(|(n, core)| {
            format!(
                "proc{n} {:?} reason={:#x} line={} file={:?}",
                core.state, core.reason, core.line, core.file
            )
        })
        .collect();
    if ended.is_empty() {
        "both cores running".into()
    } else {
        ended.join(", ")
    }
}

fn status(phase: &str, status: &Status) {
    let [proc0, proc1] = &status.cores;
    println!(
        "UNOBSERVED_HW_STATUS phase={phase} shm={:?} pcie={} scmi={} proc0={:?} proc1={:?}",
        status.shm, status.pcie, status.scmi, proc0.state, proc1.state
    );
}
