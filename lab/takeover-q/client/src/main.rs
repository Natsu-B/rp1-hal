//! The Linux side of `lab/takeover-q` (see its README):
//!
//! ```text
//! takeover-q-client expect --subset bar2-keep
//! takeover-q-client run --subset bar2-keep --dir DIR --commit SHA --image SHA256 --note SHA256
//! ```
//!
//! `run` is the supervisor: it starts the link, S and the load, writes the log and stops
//! everything when S stops. It maps no device memory after the link's startup. The other
//! processes are the same program: S for the whole boot, O, M and H for one trial.
#[cfg(feature = "fake")]
mod fake;
mod nodes;
#[allow(dead_code)] // Proc1's side runs here only in a fake run.
#[path = "../../src/observer.rs"]
mod observer;
mod plan;
mod record;
mod report;
mod shared;
mod successor;
mod supervisor;
mod system;
mod worker;

use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering::Acquire};

/// The limit of every wait for another process of a trial.
pub const WAIT_NS: u64 = 200_000_000;

/// Why a trial could not be finished. Only [`Fail::LockFree`] is a wrong value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Fail {
    Setup = 1,
    /// A wait reached its limit.
    Time,
    AllOnes,
    Session,
    Lock,
    /// A lock that another process holds was granted.
    LockFree,
    /// O, M or H gave up.
    Worker,
    /// RP1 gave no answer or a wrong one.
    Answer,
    /// RP1 never saw a stable block.
    Unstable,
    /// A process ended in another way than planned.
    Child,
    Load,
    /// The plan holds a value or an address that it must not hold.
    Plan,
    /// A worker did not come up, so nothing was handed over.
    Invalid,
}
pub type Result<T> = std::result::Result<T, Fail>;

/// Wait until `flag` holds the number of this trial.
pub fn wait(flag: &AtomicU32, trial: u32, alive: impl Fn() -> Result<()>) -> Result<()> {
    let start = system::now_ns();
    while flag.load(Acquire) != trial {
        alive()?;
        if system::since_ns(start) > WAIT_NS {
            return Err(Fail::Time);
        }
        std::thread::yield_now();
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match supervisor::main(&args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("takeover-q: {error}");
            ExitCode::from(2)
        }
    }
}
