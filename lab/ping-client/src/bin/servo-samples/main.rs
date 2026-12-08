//! Reads the `samples` ring of `lab/servo-skeleton` and prints one summary line.
//!
//! ```text
//! servo-samples [COUNT [TIMEOUT_MS]]
//! ```
//!
//! Opens the link, waits until it is Ready and reads COUNT samples (default 1,000) within
//! TIMEOUT_MS (default 5,000). Each sample's duty is compared with the magnitude of its
//! position. Prints the firmware status before and after, then
//! `SERVO_SAMPLES …` (see [`summary::Summary`]). Exits non-zero when the ring reported a loss
//! or an error, or fewer than COUNT samples arrived. `lab/servo-skeleton/verify.py` judges the
//! values.
mod summary;

use rp1_linux::{Error, Firmware, Status};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};
use summary::{Sample, Summary};

const READY_TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    match run() {
        Ok(summary) if summary.passed() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            println!("SERVO_SAMPLES_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

fn arguments() -> Result<(usize, Duration), String> {
    let usage = || "usage: servo-samples [COUNT [TIMEOUT_MS]]".to_string();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let number = |index: usize, default: u64| -> Result<u64, String> {
        args.get(index)
            .map_or(Ok(default), |text| text.parse().map_err(|_| usage()))
    };
    if args.len() > 2 {
        return Err(usage());
    }
    let count = number(0, 1000)?;
    let timeout = number(1, 5000)?;
    if count < 2 {
        return Err(usage());
    }
    Ok((count as usize, Duration::from_millis(timeout)))
}

fn run() -> Result<Summary, Box<dyn std::error::Error>> {
    let (count, timeout) = arguments()?;
    let fw = Firmware::open()?;
    status("before", &fw.status()?);
    let generation = fw.wait_ready(READY_TIMEOUT)?;
    println!("SERVO_READY generation={generation}");
    let mut rx = fw.ring_rx::<Sample>("samples")?;
    let end = Instant::now() + timeout;
    let (mut samples, mut lost, mut error) = (Vec::with_capacity(count), 0u64, None);
    while samples.len() < count {
        match rx.recv_until(end) {
            Ok(sample) => samples.push(sample),
            Err(Error::Lost(n)) => lost += u64::from(n),
            Err(Error::Timeout) => break,
            Err(other) => {
                error = Some(other);
                break;
            }
        }
    }
    let summary = Summary::new(&samples, count, lost, u32::from(error.is_some()));
    if let Some(error) = error {
        println!("SERVO_SAMPLES_RECV_ERROR {error}");
    }
    println!("{summary}");
    status("after", &fw.status()?);
    Ok(summary)
}

fn status(phase: &str, status: &Status) {
    let [proc0, proc1] = &status.cores;
    println!(
        "SERVO_STATUS phase={phase} shm={:?} pcie={} scmi={} proc0={:?} proc1={:?}",
        status.shm, status.pcie, status.scmi, proc0.state, proc1.state
    );
}
