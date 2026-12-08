//! Commands `lab/link-wake` (`--features firmware`) through link SRAM and counts the `rp1:irq`
//! interrupts each command raises.
//!
//! ```text
//! link-wake-probe [--wait-ms N] [CORE:COMMAND ...]
//! ```
//!
//! Holds `rp1:irq` exclusively for the whole run and unmasks it after every interrupt it
//! consumes (`uio_pdrv_genirq` masks the vector in its handler; see
//! [`rp1_linux::fixture::IrqEvents`]). It first counts the interrupts that arrive within the wait
//! after opening, then for each `CORE:COMMAND` in order stores the command word, rings that
//! core's force (pin 26 + core) and counts the interrupts within the wait. Commands, from the
//! fixture's README: 1 stop, 2 panic, 3 UsageFault, 4 proc1 test pulse. Prints one
//! `LINK_WAKE_OPEN`, one `LINK_WAKE_CMD` per command and `LINK_WAKE_END`;
//! `lab/link-wake/verify.py` judges them.
mod interrupts;

use rp1_linux::{
    CoreStatus, Monitor,
    fixture::{Force, IrqEvents, LinkWords},
};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};

/// Link SRAM words of the fixture (lab/link-wake/README.md).
const COMMAND: [usize; 2] = [0x24, 0x28];
const VECTOR_STATE: usize = 0x2c;
/// The fixture's doorbell pins: GPIO26 force on proc0, GPIO27 on proc1.
const FORCE_PIN: u8 = 26;
const DEFAULT_WAIT: Duration = Duration::from_millis(500);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, PartialEq)]
struct Plan {
    wait: Duration,
    commands: Vec<(u8, u32)>,
}

const USAGE: &str =
    "usage: link-wake-probe [--wait-ms N] [CORE:COMMAND ...] (CORE 0|1, COMMAND 1..=4)";

fn parse(args: &[String]) -> std::result::Result<Plan, String> {
    let mut plan = Plan {
        wait: DEFAULT_WAIT,
        commands: Vec::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--wait-ms" {
            let ms = args
                .next()
                .and_then(|text| text.parse().ok())
                .ok_or(USAGE)?;
            plan.wait = Duration::from_millis(ms);
            continue;
        }
        let (core, command) = arg.split_once(':').ok_or(USAGE)?;
        let core: u8 = core.parse().map_err(|_| USAGE)?;
        let command: u32 = command.parse().map_err(|_| USAGE)?;
        if core > 1 || !(1..=4).contains(&command) {
            return Err(USAGE.into());
        }
        plan.commands.push((core, command));
    }
    Ok(plan)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args).map_err(Into::into).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("LINK_WAKE_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

fn cores(monitor: &Monitor) -> Result<String> {
    let status = monitor.status()?;
    let text = |name: &str, core: &CoreStatus| {
        format!("{name}={:?} {name}_reason={}", core.state, core.reason)
    };
    let [proc0, proc1] = &status.cores;
    Ok(format!("{} {}", text("proc0", proc0), text("proc1", proc1)))
}

fn run(plan: Plan) -> Result<()> {
    let link = LinkWords::open()?;
    let monitor = Monitor::open()?;
    let start = interrupts::read()?;
    let mut irq = IrqEvents::open()?;
    let at_open = irq.count_until(Instant::now() + plan.wait)?.events;
    println!(
        "LINK_WAKE_OPEN cmd0={} cmd1={} vector={} irq={at_open} {}",
        link.read(COMMAND[0])?,
        link.read(COMMAND[1])?,
        link.read(VECTOR_STATE)?,
        cores(&monitor)?
    );
    let mut total = at_open;
    for (core, command) in plan.commands {
        let index = usize::from(core);
        link.write(COMMAND[index], command)?;
        let readback = link.read(COMMAND[index])?;
        Force::open(core, FORCE_PIN + core)?.ring();
        let count = irq.count_until(Instant::now() + plan.wait)?.events;
        total += count;
        println!(
            "LINK_WAKE_CMD core={core} command={command} readback={readback} irq={count} vector={} {}",
            link.read(VECTOR_STATE)?,
            cores(&monitor)?
        );
    }
    let end = interrupts::read()?;
    println!(
        "LINK_WAKE_END irq={total} proc_interrupts_before={start} proc_interrupts_after={end}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn plans() {
        assert_eq!(
            parse(&args("--wait-ms 200 1:4 1:1")),
            Ok(Plan {
                wait: Duration::from_millis(200),
                commands: vec![(1, 4), (1, 1)],
            })
        );
        assert_eq!(parse(&args("")).map(|p| p.commands.len()), Ok(0));
        for bad in ["2:1", "1:5", "1:0", "1", "x:1", "--wait-ms", "--wait-ms x"] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }
}
