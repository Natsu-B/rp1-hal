use rp1_linux::{Client, Firmware};
use std::{
    fs::File,
    io::Read,
    time::{Duration, Instant},
};

#[cfg(feature = "ping-test")]
#[path = "../../../lab/ping/motor_baseline.rs"]
mod motor_baseline;
#[cfg(feature = "ping-test")]
#[path = "../../../lab/ping/motor_irq.rs"]
mod motor_irq;
#[cfg(feature = "ping-test")]
#[path = "../../../lab/ping/client.rs"]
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
    #[cfg(feature = "ping-test")]
    if args.first().is_some_and(|arg| arg == "--test") {
        return ping_test::run(&args[1..]);
    }
    #[cfg(feature = "ping-test")]
    if args.first().is_some_and(|arg| arg == "--baseline") {
        return motor_baseline::run(&args[1..]);
    }
    #[cfg(feature = "ping-test")]
    if args.first().is_some_and(|arg| arg == "--alarm-baseline") {
        return motor_irq::run(&args[1..]);
    }
    let (legacy, args) = match args.as_slice() {
        [flag, rest @ ..] if flag == "--legacy" => (true, rest),
        args => (false, args),
    };
    let open = if legacy {
        Firmware::open_legacy
    } else {
        Firmware::open
    };
    if args == ["--channel"] {
        return channel_echo(open()?);
    }
    let rounds = match args {
        [] => 1000,
        [rounds] => rounds.parse()?,
        _ => return Err("usage: linux-ping [--legacy] [rounds | --channel]".into()),
    };
    if rounds == 0 {
        return Err("rounds must be positive".into());
    }
    let fw = open()?;
    fw.wait_ready(Duration::from_secs(10))?;
    let mut client = fw.client("ping")?;
    rtt(&mut client, rounds, "")?;
    println!("EXAMPLE_END name=rpc result=PASS");
    Ok(())
}

fn channel_echo(fw: Firmware) -> Result<()> {
    fw.wait_ready(Duration::from_secs(10))?;
    let mut channel = fw.channel::<u32, u32>("channel")?;

    let mut bytes = [0; 4];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let nonce = u32::from_ne_bytes(bytes);
    // A previous timed-out run may have left a reply in the ring.
    while channel.try_recv()?.is_some() {}
    channel.send_until(&nonce, Instant::now() + CALL_TIMEOUT)?;
    let reply = channel
        .recv(Some(CALL_TIMEOUT))?
        .ok_or("channel reply timed out")?;
    if reply != nonce {
        return Err(format!("channel sent {nonce:#010x}, received {reply:#010x}").into());
    }
    println!("CHANNEL_ECHO nonce={nonce:#010x}");
    println!("EXAMPLE_END name=channel result=PASS");
    Ok(())
}

fn echo(client: &mut Client<u32, u32>, value: u32) -> Result<u128> {
    let start = Instant::now();
    let reply = client.call(&value, CALL_TIMEOUT)?;
    let elapsed = start.elapsed().as_micros();
    if reply != value {
        return Err(format!("ping {value}: received {reply}").into());
    }
    Ok(elapsed)
}

fn rtt(client: &mut Client<u32, u32>, rounds: u32, mode: &str) -> Result<()> {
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
