//! V7 link baseline. Keep file writes and formatting outside the timed exchanges.

use super::{CALL_TIMEOUT, Result};
use rp1_linux::{Client, Firmware, RingRx, RingTx, WaitStats};
use rp1_proto::note::{LINK_WAKE, LINK_WAKE_VERSION, LinkWake, Note, SHM_REGION, ShmRegion};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Write},
    time::{Duration, Instant},
};

const ROUNDS: usize = 5_000;
const IDLE: Duration = Duration::from_secs(1);
const LIMIT: Duration = Duration::from_secs(60);

pub fn run(args: &[String]) -> Result<()> {
    let [mode, path] = args else {
        return Err("usage: linux-ping --baseline irq|poll samples.txt".into());
    };
    let irq = match mode.as_str() {
        "irq" => true,
        "poll" => false,
        _ => return Err("baseline mode must be irq or poll".into()),
    };
    let mut nonce = [0; 4];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let run = u32::from_ne_bytes(nonce);
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut output = BufWriter::new(file);
    writeln!(output, "MOTOR_LINK_START run={run:08x} mode={mode}")?;
    let result = measure(irq, run, &mut output);
    output.flush()?;
    match result {
        Ok(metrics) => {
            println!(
                "MOTOR_LINK_BASELINE_END run={run:08x} mode={mode} rpc={ROUNDS} channel=2 idle=2 failed=0 min_ns={} p50_ns={} p99_ns={} max_ns={} elapsed_ms={} result=PASS",
                metrics[0], metrics[1], metrics[2], metrics[3], metrics[4]
            );
            Ok(())
        }
        Err(error) => {
            println!("MOTOR_LINK_BASELINE_END run={run:08x} mode={mode} result=FAIL");
            Err(error)
        }
    }
}

fn measure(irq: bool, run: u32, output: &mut impl Write) -> Result<[u128; 5]> {
    check_note(irq)?;
    let start = Instant::now();
    let fw = Firmware::open()?;
    let generation = fw.wait_ready(Duration::from_secs(10))?;
    let mut rpc = fw.client("ping")?;
    let (mut tx, mut rx) = fw.channel::<u32, u32>("channel")?.split();

    let (idle_rpc, rpc_wakes) = after_idle(|| rpc.wait_stats().woken);
    let mut samples = Vec::with_capacity(ROUNDS);
    for seq in 0..ROUNDS {
        if start.elapsed() >= LIMIT {
            return Err("baseline run deadline".into());
        }
        let value = run.wrapping_add(seq as u32);
        samples.push(rpc_echo(&mut rpc, value));
        if !samples[seq].exact() {
            break;
        }
    }
    let rpc_first_wake = samples.first().map_or(0, |s| s.woken);
    let rpc_total_wakes = rpc.wait_stats().woken - rpc_wakes;

    let first_channel = run ^ (1 << 31);
    let (idle_channel, channel_wakes) = after_idle(|| rx.wait_stats().woken);
    let channel_samples = [
        channel_echo(&mut tx, &mut rx, first_channel),
        channel_echo(&mut tx, &mut rx, first_channel.wrapping_add(1)),
    ];
    let elapsed = start.elapsed();

    writeln!(output, "MOTOR_LINK_READY generation={generation}")?;
    writeln!(output, "MOTOR_LINK_IDLE endpoint=rpc us={idle_rpc}")?;
    for (seq, sample) in samples.iter().enumerate() {
        sample.write(output, "rpc", seq)?;
    }
    writeln!(output, "MOTOR_LINK_IDLE endpoint=channel us={idle_channel}")?;
    for (seq, sample) in channel_samples.iter().enumerate() {
        sample.write(output, "channel", seq)?;
    }
    let channel_first_wake = channel_samples[0].woken;
    let channel_total_wakes = rx.wait_stats().woken - channel_wakes;
    let extra_reply = rx.try_recv()?.is_some();
    writeln!(
        output,
        "MOTOR_LINK_WAKE rpc_first={rpc_first_wake} rpc_total={rpc_total_wakes} channel_first={channel_first_wake} channel_total={channel_total_wakes} extra={}",
        u8::from(extra_reply)
    )?;
    writeln!(output, "MOTOR_LINK_TIME elapsed_ms={}", elapsed.as_millis())?;

    if samples.len() != ROUNDS
        || !samples.iter().chain(&channel_samples).all(Sample::exact)
        || extra_reply
        || elapsed >= LIMIT
    {
        return Err("missing, late, duplicate or incorrect echo".into());
    }
    if irq {
        if rpc_first_wake == 0 || channel_first_wake == 0 {
            return Err("the first reply after idle did not wake the Linux IRQ wait".into());
        }
    } else if rpc_total_wakes != 0 || channel_total_wakes != 0 {
        return Err("polling endpoints reported an IRQ wake".into());
    }

    let mut rtt: Vec<_> = samples.iter().map(|sample| sample.ns).collect();
    rtt.sort_unstable();
    let p99 = rtt[(ROUNDS * 99).div_ceil(100) - 1];
    let max = rtt[ROUNDS - 1];
    if irq && (p99 > 100_000 || max > 1_000_000) {
        return Err(format!("IRQ RTT exceeds the bound (p99={p99} ns, max={max} ns)").into());
    }
    Ok([
        rtt[0],
        rtt[(ROUNDS * 50).div_ceil(100) - 1],
        p99,
        max,
        elapsed.as_millis(),
    ])
}

fn check_note(irq: bool) -> Result<()> {
    let bytes = fs::read("/sys/firmware/devicetree/base/rp1-firmware/rp1,note")?;
    let note = Note::parse(&bytes).map_err(rp1_linux::Error::from)?;
    let wake = note.get(LINK_WAKE).ok_or("missing link startup record")?;
    let wake = LinkWake::parse(wake.value).map_err(rp1_linux::Error::from)?;
    if note.version() != LINK_WAKE_VERSION || wake.startup_doorbell != Some(26) || wake.owner != 1 {
        return Err("baseline needs the v3 request-driven link".into());
    }
    for name in ["ping-dn", "ping-up", "channel-dn", "channel-up"] {
        let count = note
            .records()
            .filter_map(std::result::Result::ok)
            .filter(|record| record.kind == SHM_REGION)
            .filter_map(|record| ShmRegion::parse(record.value).ok())
            .filter(|region| region.name == name && region.core == 2 && region.notify_irq == irq)
            .count();
        if count != 1 {
            return Err(format!("unexpected {name} owner or wait mode").into());
        }
    }
    Ok(())
}

fn after_idle(wakes: impl FnOnce() -> u64) -> (u128, u64) {
    let start = Instant::now();
    std::thread::sleep(IDLE);
    (start.elapsed().as_micros(), wakes())
}

struct Sample {
    value: u32,
    reply: std::result::Result<Option<u32>, rp1_linux::Error>,
    ns: u128,
    woken: u64,
}

impl Sample {
    fn exact(&self) -> bool {
        matches!(self.reply, Ok(Some(value)) if value == self.value)
    }

    fn write(&self, output: &mut impl Write, endpoint: &str, seq: usize) -> std::io::Result<()> {
        match self.reply {
            Ok(Some(reply)) => writeln!(
                output,
                "MOTOR_LINK_SAMPLE endpoint={endpoint} seq={seq} tx={:08x} rx={reply:08x} ns={} woken={}",
                self.value, self.ns, self.woken
            ),
            _ => writeln!(
                output,
                "MOTOR_LINK_ERROR endpoint={endpoint} seq={seq} tx={:08x} reply={:?} ns={} woken={}",
                self.value, self.reply, self.ns, self.woken
            ),
        }
    }
}

fn sample(
    value: u32,
    before: WaitStats,
    after: WaitStats,
    ns: u128,
    reply: std::result::Result<Option<u32>, rp1_linux::Error>,
) -> Sample {
    Sample {
        value,
        reply,
        ns,
        woken: after.woken - before.woken,
    }
}

fn rpc_echo(rpc: &mut Client<u32, u32>, value: u32) -> Sample {
    let before = rpc.wait_stats();
    let start = Instant::now();
    let reply = rpc.call_until(&value, start + CALL_TIMEOUT).map(Some);
    let ns = start.elapsed().as_nanos();
    sample(value, before, rpc.wait_stats(), ns, reply)
}

fn channel_echo(tx: &mut RingTx<u32>, rx: &mut RingRx<u32>, value: u32) -> Sample {
    let before = rx.wait_stats();
    let start = Instant::now();
    let end = start + CALL_TIMEOUT;
    let reply = tx
        .send_until(&value, end)
        .and_then(|()| rx.wait(end))
        .and_then(|()| rx.try_recv());
    let ns = start.elapsed().as_nanos();
    sample(value, before, rx.wait_stats(), ns, reply)
}
