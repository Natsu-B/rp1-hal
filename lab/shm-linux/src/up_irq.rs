//! RP1 -> Linux notification from proc0 of lab/irq-proof (the `host_irq` owner there, while
//! it also serves SCMI and PCIe): proc0's TIMER_0 handler records the ticks. Proc0's
//! thread sends `events0` and `tick0`, and Linux sleeps on `rp1:irq` between messages.
//!
//! - `host0-irq [count]`: `events0` alone, a burst run and a paced run (where Linux must
//!   sleep). `RINGIRQ0 name=..` per run, `RINGIRQ0_PASS` if every run has no missing or
//!   corrupt message and, in the paced run, slept, was woken and found data only at its
//!   deadline in at most 1 % of its sleeps.
//! - `mix-irq [count]`: both rings at once, Linux waiting on both with `Firmware::wait_any`.
//!   `MIXIRQ ... late_pct=.. missing=..` and `MIXIRQ_PASS` (late at most 1 % of the waits).
//! - `irq-listener`: a second process must get Busy at wait_ready while the first
//!   holds the listener, then attach to the same generation after the first releases it.
use crate::irq_common::{Checker, EVENTS, Ids, TICK_REPORT, TICKS, command, parse_args};
use crate::irq_message::Message;
use crate::{Control, READY, Result, request_with, response};
use rp1_linux::{Error, Firmware, RingRx};
use std::process::Command;
use std::time::{Duration, Instant};

/// Ticks of the mixed runs: one every 500 µs for a second.
const TICK_COUNT: u32 = 2000;
const TICK_PERIOD_US: u32 = 500;
/// How long a run may take.
const LIMIT: Duration = Duration::from_secs(180);
const LATE_WAIT: Duration = Duration::from_millis(10);

/// Receive what is there into `checker`; returns how many.
fn take(rx: &mut RingRx<Message>, checker: &mut Checker) -> Result<usize> {
    let mut buf = [[0u32; 4]; 64];
    let n = rx.try_recv_into(&mut buf)?;
    for m in &buf[..n] {
        checker.check(m);
    }
    Ok(n)
}

/// `host0-irq`.
pub fn host0(args: impl Iterator<Item = String>) -> Result<()> {
    let (_, count) = parse_args(args, &[], 100_000)?;
    let fw = Firmware::open()?;
    fw.wait_ready(READY)?;
    let mut events = fw.ring_rx::<Message>("events0")?;
    let mut ctrl = fw.block::<Control>("control0")?;
    drop(fw);
    let mut ids = Ids::new();
    let mut failed = Vec::new();
    // (name, batch, gap_us, must sleep)
    for (name, batch, gap_us, paced) in [("burst-irq", 32, 0, false), ("paced-irq", 32, 100, true)]
    {
        let generation = ids.next();
        let id = ids.next();
        let stats0 = events.wait_stats();
        let start = request_with(&mut ctrl, id, EVENTS, count, generation, &[batch, gap_us])?;
        let mut checker = Checker::new(generation);
        let mut buf = [[0u32; 4]; 32];
        while checker.received + checker.corrupt < count && start.elapsed() < LIMIT {
            match events.wait_until(Instant::now() + LATE_WAIT) {
                Ok(()) | Err(Error::NotifyLost) => {}
                Err(Error::Timeout) => continue,
                Err(error) => return Err(error.into()),
            }
            let n = events.try_recv_into(&mut buf)?;
            for m in &buf[..n] {
                checker.check(m);
            }
        }
        let seconds = start.elapsed().as_secs_f64();
        response(&ctrl, id, start)?;
        let s = events.wait_stats();
        let (sleeps, woken, late) = (
            s.sleeps - stats0.sleeps,
            s.woken - stats0.woken,
            s.late - stats0.late,
        );
        let missing = count - checker.received.min(count);
        let check = if missing != 0 || checker.corrupt != 0 {
            "FAIL(messages)"
        } else if paced && sleeps == 0 {
            "INCONCLUSIVE(never-slept)"
        } else if sleeps > 0 && (woken == 0 || late * 100 > sleeps) {
            "FAIL(not-notified)"
        } else {
            "ok"
        };
        if check != "ok" {
            failed.push(name);
        }
        println!(
            "RINGIRQ0 name={name} n={} missing={missing} corrupt={} stale={} batch={batch} \
             gap_us={gap_us} seconds={seconds:.6} sleeps={sleeps} woken={woken} late={late} \
             check={check}",
            checker.received, checker.corrupt, checker.stale
        );
        // Let a trailing pulse land before the next run's counters start.
        std::thread::sleep(Duration::from_millis(50));
    }
    if !failed.is_empty() {
        println!("RINGIRQ0_FAIL runs={failed:?}");
        return Err("host0-irq failed".into());
    }
    println!("RINGIRQ0_PASS count={count}");
    Ok(())
}

/// Starts the tick run, then the event stream (answered when it is sent): returns the event
/// request's id and time.
fn start_both(
    ctrl: &mut rp1_linux::Block<Control>,
    ids: &mut Ids,
    count: u32,
    events: u32,
    ticks: u32,
) -> Result<(u32, Instant)> {
    command(ctrl, ids, TICKS, TICK_COUNT, ticks, &[TICK_PERIOD_US])?;
    let id = ids.next();
    let start = request_with(ctrl, id, EVENTS, count, events, &[32, 100])?;
    Ok((id, start))
}

/// `mix-irq`.
pub fn mix(args: impl Iterator<Item = String>) -> Result<()> {
    let (_, count) = parse_args(args, &[], 100_000)?;
    let fw = Firmware::open()?;
    fw.wait_ready(READY)?;
    let mut events = fw.ring_rx::<Message>("events0")?;
    let mut ticks = fw.ring_rx::<Message>("tick0")?;
    let mut ctrl = fw.block::<Control>("control0")?;
    let mut ids = Ids::new();
    let (events_gen, ticks_gen) = (ids.next(), ids.next());
    let (mut got_events, mut got_ticks) = (Checker::new(events_gen), Checker::new(ticks_gen));
    let (id, start) = start_both(&mut ctrl, &mut ids, count, events_gen, ticks_gen)?;
    let (mut waits, mut late) = (0u32, 0u32);
    let mut idle_since = Instant::now();
    while start.elapsed() < LIMIT {
        let n = take(&mut events, &mut got_events)? + take(&mut ticks, &mut got_ticks)?;
        if n != 0 {
            idle_since = Instant::now();
            continue;
        }
        let all_events = got_events.received + got_events.corrupt >= count;
        let all_ticks = got_ticks.received + got_ticks.corrupt >= TICK_COUNT;
        // Ticks found the ring full are not sent: stop once nothing came for a while.
        if all_events && (all_ticks || idle_since.elapsed() > Duration::from_secs(2)) {
            break;
        }
        let t = Instant::now();
        // Data found at the deadline without its count is ready too.
        let ready = match fw.wait_any(&mut [&mut events, &mut ticks], Duration::from_secs(1)) {
            Ok(_) | Err(Error::NotifyLost) => true,
            Err(Error::Timeout) => false,
            Err(error) => return Err(error.into()),
        };
        waits += 1;
        late += u32::from(ready && t.elapsed() >= LATE_WAIT);
    }
    let seconds = start.elapsed().as_secs_f64();
    response(&ctrl, id, start)?;
    let r = command(&mut ctrl, &mut ids, TICK_REPORT, 0, 0, &[])?;
    let (sent_ticks, full, tick_errors, tick_late_us) = (r[8], r[9], r[10], r[11]);
    let missing = (count - got_events.received.min(count))
        + (sent_ticks - got_ticks.received.min(sent_ticks));
    let corrupt = got_events.corrupt + got_ticks.corrupt;
    let late_pct = 100.0 * f64::from(late) / f64::from(waits.max(1));
    println!(
        "MIXIRQ events={} ticks={} ticks_sent={sent_ticks} ticks_full={full} \
         tick_errors={tick_errors} tick_late_max_us={tick_late_us} missing={missing} \
         corrupt={corrupt} waits={waits} late={late} late_pct={late_pct:.2} seconds={seconds:.3}",
        got_events.received, got_ticks.received
    );
    if missing == 0
        && corrupt == 0
        && tick_errors == 0
        && sent_ticks > 0
        && sent_ticks + full == TICK_COUNT
        && late_pct <= 1.0
    {
        println!("MIXIRQ_PASS");
        Ok(())
    } else {
        println!("MIXIRQ_FAIL");
        Err("mix-irq failed".into())
    }
}

/// Keep the parent's listener open through the refusal check. Each child opens its own UIO fd.
pub fn listener() -> Result<()> {
    let fw = Firmware::open()?;
    let generation = fw.wait_ready(READY)?;
    let executable = std::env::current_exe()?;
    let check_child = |expected: &str| -> Result<()> {
        let status = Command::new(&executable)
            .args(["irq-listener-child", expected, &generation.to_string()])
            .status()?;
        if !status.success() {
            return Err(format!("IRQ listener child expected {expected}, exited {status}").into());
        }
        Ok(())
    };
    check_child("busy")?;
    drop(fw);
    check_child("ready")?;
    println!("IRQ_LISTENER_PASS generation={generation}");
    Ok(())
}

pub fn listener_child(mut args: impl Iterator<Item = String>) -> Result<()> {
    let expected = args.next().ok_or("expected busy or ready")?;
    let generation: u32 = args.next().ok_or("missing generation")?.parse()?;
    if args.next().is_some() {
        return Err("unexpected listener child argument".into());
    }
    match (expected.as_str(), Firmware::open()?.wait_ready(READY)) {
        ("busy", Err(Error::Busy)) => println!("IRQ_LISTENER_BUSY"),
        ("ready", Ok(actual)) if actual == generation => {
            println!("IRQ_LISTENER_READY generation={generation}");
        }
        (expected, actual) => {
            return Err(format!(
                "IRQ listener: expected {expected} generation={generation}, got {actual:?}"
            )
            .into());
        }
    }
    Ok(())
}
