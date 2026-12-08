//! Reads the `lap` ring of `lab/ring-lap` while its writer laps the reader, and checks every
//! message it returns.
//!
//! ```text
//! ring-lap [SECONDS]
//! ```
//!
//! Opens the link, waits until it is Ready and calls `try_recv` for SECONDS (default 60), with a
//! random pause of 0 to 7 µs after each call so that copies start at varying points of the
//! writer's sends (a few µs each) while the reader stays close behind the writer. Each result counts as a whole message, a corrupt one (its words name two
//! sequence numbers), `Lost(n)`, empty or another error (which ends the run); see
//! [`tally::Tally`]. Prints the firmware status before and after, then `RING_LAP …`. Exits
//! non-zero unless every message was whole, in order and accounted for.
//! `lab/ring-lap/verify.py` judges the counts.
//!
//! `lab/ring-lap/control` builds this same file against the reader before the re-read fix, as a
//! sensitivity control; it prints `reader=ring-lap-control`.
// The writer's half, `payload::fill`, is used by tests only here.
#[cfg_attr(not(test), allow(dead_code))]
mod payload;
mod tally;

use payload::Lap;
use rp1_linux::{Error, Firmware, Status};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};
use tally::{Summary, Tally};

const READY_TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            println!("RING_LAP_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

fn arguments() -> Result<u64, String> {
    let usage = || "usage: ring-lap [SECONDS]".to_string();
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => Ok(60),
        [seconds] => seconds.parse().ok().filter(|&s| s > 0).ok_or_else(usage),
        _ => Err(usage()),
    }
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let seconds = arguments()?;
    let fw = Firmware::open()?;
    status("before", &fw.status()?);
    let generation = fw.wait_ready(READY_TIMEOUT)?;
    println!("RING_LAP_READY generation={generation}");
    let mut rx = fw.ring_rx::<Lap>("lap")?;
    let mut tally = Tally::default();
    let mut random = Xorshift::seeded();
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        match rx.try_recv() {
            Ok(Some(message)) => tally.message(&message),
            Ok(None) => tally.empty(),
            Err(Error::Lost(n)) => tally.lost(n),
            Err(other) => {
                tally.error();
                println!("RING_LAP_RECV_ERROR {other}");
                break;
            }
        }
        pause(Duration::from_micros(random.next() % 8));
    }
    let reader = env!("CARGO_BIN_NAME");
    println!(
        "{}",
        Summary {
            reader,
            seconds,
            tally: &tally
        }
    );
    status("after", &fw.status()?);
    Ok(tally.passed())
}

/// Busy-waits `pause`: a sleep would round every pause up to the scheduler's granularity.
fn pause(pause: Duration) {
    let end = Instant::now() + pause;
    while Instant::now() < end {
        std::hint::spin_loop();
    }
}

struct Xorshift(u64);

impl Xorshift {
    fn seeded() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        Self(now | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn status(phase: &str, status: &Status) {
    let [proc0, proc1] = &status.cores;
    println!(
        "RING_LAP_STATUS phase={phase} shm={:?} pcie={} scmi={} proc0={:?} proc1={:?}",
        status.shm, status.pcie, status.scmi, proc0.state, proc1.state
    );
}
