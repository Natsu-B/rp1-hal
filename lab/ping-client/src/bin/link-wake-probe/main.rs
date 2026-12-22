//! Commands `lab/link-wake` (`--features firmware`) through link SRAM and counts the `rp1:irq`
//! interrupts each command raises.
//!
//! ```text
//! link-wake-probe [--wait-ms N] [--quiet-ms N] [CORE:COMMAND ...]
//! ```
//!
//! Holds `rp1:irq` exclusively for the whole run and enables it again after every interrupt it
//! reads (`uio_pdrv_genirq` disables it in its handler; see
//! [`rp1_linux::fixture::IrqEvents`]). It first counts what arrives within the wait after
//! opening. Then, for each `CORE:COMMAND` in order, with sequence numbers from 1:
//!
//! 1. counts what arrives in a quiet window (`stale`: activity not caused by this command);
//! 2. reads the kernel's `rp1:irq` count, stores `sequence << 8 | command` in the core's command
//!    word, reads it back and rings the core's force (pin 26 + core);
//! 3. counts the interrupts within the wait (`irq`, and `late` if one was ready to read at the
//!    deadline), reads the kernel count again (`kernel`: its delta) and proc1's completion word.
//!
//! Commands, from the fixture's README: 1 stop, 2 panic, 3 UsageFault, 4 proc1 test pulse.
//! Prints one `LINK_WAKE_OPEN`, one `LINK_WAKE_CMD` per command in execution order and
//! `LINK_WAKE_END`; `lab/link-wake/verify.py` judges them.
mod interrupts;

use rp1_linux::{
    CoreStatus, Monitor,
    fixture::{Force, IrqEvents, LabWords},
};
use std::{
    process::ExitCode,
    time::{Duration, Instant},
};

/// Link SRAM words of the fixture (lab/link-wake/README.md).
const COMMAND: [usize; 2] = [rp1_proto::lab::slot(0x24), rp1_proto::lab::slot(0x28)];
const VECTOR_STATE: usize = rp1_proto::lab::slot(0x2c);
const PROC1_COMPLETION: usize = rp1_proto::lab::slot(0x34);
/// The fixture's doorbell pins: GPIO26 force on proc0, GPIO27 on proc1.
const FORCE_PIN: u8 = 26;
const DEFAULT_WAIT: Duration = Duration::from_millis(500);
const DEFAULT_QUIET: Duration = Duration::from_millis(200);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, PartialEq)]
struct Plan {
    wait: Duration,
    quiet: Duration,
    commands: Vec<(u8, u32)>,
}

const USAGE: &str = "usage: link-wake-probe [--wait-ms N] [--quiet-ms N] [CORE:COMMAND ...] \
                     (CORE 0|1, COMMAND 1..=4)";

fn parse(args: &[String]) -> std::result::Result<Plan, String> {
    let mut plan = Plan {
        wait: DEFAULT_WAIT,
        quiet: DEFAULT_QUIET,
        commands: Vec::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--wait-ms" || arg == "--quiet-ms" {
            let ms = args
                .next()
                .and_then(|text| text.parse().ok())
                .ok_or(USAGE)?;
            *if arg == "--wait-ms" {
                &mut plan.wait
            } else {
                &mut plan.quiet
            } = Duration::from_millis(ms);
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

/// The command word for the `sequence`th command (from 1).
fn word(sequence: usize, command: u32) -> Result<u32> {
    u32::try_from(sequence)
        .ok()
        .filter(|s| *s < 1 << 24)
        .map(|s| s << 8 | command)
        .ok_or_else(|| "too many commands".into())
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

fn completion(link: &LabWords) -> Result<String> {
    let word = link.read(PROC1_COMPLETION)?;
    Ok(format!(
        "completion_seq={} outcome={}",
        word >> 8,
        word & 0xff
    ))
}

fn run(plan: Plan) -> Result<()> {
    let link = LabWords::open()?;
    let monitor = Monitor::open()?;
    let start = interrupts::read()?;
    let mut irq = IrqEvents::open()?;
    let at_open = irq.count_until(Instant::now() + plan.wait)?;
    println!(
        "LINK_WAKE_OPEN irq={} late={} cmd0={:#x} cmd1={:#x} vector={} {} {}",
        at_open.events,
        u8::from(at_open.ready_at_deadline),
        link.read(COMMAND[0])?,
        link.read(COMMAND[1])?,
        link.read(VECTOR_STATE)?,
        completion(&link)?,
        cores(&monitor)?
    );
    let (mut total, mut stale_total) = (at_open.events, 0);
    let forces = [Force::open(0, FORCE_PIN)?, Force::open(1, FORCE_PIN + 1)?];
    for (index, (core, command)) in plan.commands.into_iter().enumerate() {
        let sequence = index + 1;
        let stale = irq.count_until(Instant::now() + plan.quiet)?;
        let kernel_before = interrupts::read()?;
        let word = word(sequence, command)?;
        let slot = COMMAND[usize::from(core)];
        link.write(slot, word)?;
        let readback = link.read(slot)?;
        forces[usize::from(core)].ring()?;
        let count = irq.count_until(Instant::now() + plan.wait)?;
        let kernel = interrupts::read()?.wrapping_sub(kernel_before);
        total += stale.events + count.events;
        stale_total += stale.events;
        println!(
            "LINK_WAKE_CMD seq={sequence} core={core} command={command} word={word:#x} \
             readback={readback:#x} stale={} stale_late={} irq={} late={} kernel={kernel} \
             vector={} {} {}",
            stale.events,
            u8::from(stale.ready_at_deadline),
            count.events,
            u8::from(count.ready_at_deadline),
            link.read(VECTOR_STATE)?,
            completion(&link)?,
            cores(&monitor)?
        );
    }
    let end = interrupts::read()?;
    println!(
        "LINK_WAKE_END irq={total} stale={stale_total} proc_interrupts_before={start} \
         proc_interrupts_after={end}"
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
            parse(&args("--wait-ms 200 --quiet-ms 50 1:4 1:1")),
            Ok(Plan {
                wait: Duration::from_millis(200),
                quiet: Duration::from_millis(50),
                commands: vec![(1, 4), (1, 1)],
            })
        );
        assert_eq!(parse(&args("")).map(|p| p.commands.len()), Ok(0));
        for bad in [
            "2:1",
            "1:5",
            "1:0",
            "1",
            "x:1",
            "--wait-ms",
            "--wait-ms x",
            "--quiet-ms",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn words_carry_the_sequence() {
        assert_eq!(word(2, 1).ok(), Some(0x201));
        assert!(word(1 << 24, 1).is_err());
    }
}
