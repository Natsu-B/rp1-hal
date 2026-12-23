//! Linux side of the `ping-firmware` gates and the motor alarm baseline.
include!("../../ping-firmware/aliases.rs");
use rp1_linux::Client;
use std::time::{Duration, Instant};

mod motor_baseline;
mod motor_irq;
mod ping_test;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CALL_TIMEOUT: Duration = Duration::from_secs(1);

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.split_first() {
        Some((command, rest)) if command == "--test" => ping_test::run(rest),
        Some((command, rest)) if command == "--baseline" => motor_baseline::run(rest),
        Some((command, rest)) if command == "--alarm-baseline" => motor_irq::run(rest),
        _ => Err("usage: ping-client --test|--baseline|--alarm-baseline ...".into()),
    }
}

fn echo(client: &mut Client<Ping, Pong>, value: u32) -> Result<u128> {
    let start = Instant::now();
    let reply = client.call(&value, CALL_TIMEOUT)?;
    let elapsed = start.elapsed().as_micros();
    if reply != value {
        return Err(format!("ping {value}: received {reply}").into());
    }
    Ok(elapsed)
}

fn rtt(client: &mut Client<Ping, Pong>, rounds: u32, mode: &str) -> Result<()> {
    let mut samples = (0..rounds)
        .map(|value| echo(client, value))
        .collect::<Result<Vec<_>>>()?;
    samples.sort_unstable();
    let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    println!(
        "PING_RTT{mode} n={rounds} failed=0 p50_us={} p99_us={} max_us={}",
        percentile(50),
        percentile(99),
        percentile(100)
    );
    Ok(())
}
