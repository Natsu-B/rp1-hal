//! Cycle instrument's awake-wait RTT on Linux. Buffer evidence until each timing row ends.

#[path = "../../../pm-instrument/control.rs"]
mod control;

use rp1_linux::{Client, Firmware};
use rp1_proto::note::{LINK_WAKE, LINK_WAKE_VERSION, LinkWake, Note, SHM_REGION, ShmRegion};
use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Read, Write},
    path::Path,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROUNDS: u32 = 5000;
const ROW_LIMIT: Duration = Duration::from_secs(60);
const CALL_LIMIT: Duration = Duration::from_secs(1);

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, args @ ..] = args.as_slice() else {
        return Err("usage: pm-rtt start | pm-rtt measure samples.txt".into());
    };
    check_note()?;
    let fw = Firmware::open()?;
    let generation = fw.wait_ready(Duration::from_secs(10))?;
    let mut rpc = fw.client("ping")?;
    match (mode.as_str(), args) {
        ("start", []) => {
            exact(&mut rpc, control::START)?;
            println!("PM_START generation={generation}");
        }
        ("measure", [path]) => measure(&mut rpc, generation, Path::new(path))?,
        _ => return Err("usage: pm-rtt start | pm-rtt measure samples.txt".into()),
    }
    Ok(())
}

fn check_note() -> Result<()> {
    let bytes = fs::read("/sys/firmware/devicetree/base/rp1-firmware/rp1,note")?;
    let note = Note::parse(&bytes).map_err(rp1_linux::Error::from)?;
    let wake = note.get(LINK_WAKE).ok_or("missing link startup record")?;
    let wake = LinkWake::parse(wake.value).map_err(rp1_linux::Error::from)?;
    if note.version() != LINK_WAKE_VERSION || wake.startup_doorbell != Some(26) || wake.owner != 1 {
        return Err("P-M needs the v3 request-driven link".into());
    }
    for name in ["ping-dn", "ping-up"] {
        let count = note
            .records()
            .filter_map(std::result::Result::ok)
            .filter(|record| record.kind == SHM_REGION)
            .filter_map(|record| ShmRegion::parse(record.value).ok())
            .filter(|region| region.name == name && region.core == 2 && region.notify_irq)
            .count();
        if count != 1 {
            return Err(format!("unexpected {name} owner or wait mode").into());
        }
    }
    Ok(())
}

fn exact(rpc: &mut Client<u32, u32>, value: u32) -> Result<()> {
    if rpc.call(&value, CALL_LIMIT)? != value {
        return Err(format!("bad reply to control {value:08x}").into());
    }
    Ok(())
}

fn measure(rpc: &mut Client<u32, u32>, generation: u32, path: &Path) -> Result<()> {
    let mut entropy = [0; 4];
    fs::File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let run = u32::from_le_bytes(entropy) & 0x3fff_c000;
    let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
    writeln!(out, "PM_RTT_START generation={generation} run={run:08x}")?;
    for (row_index, name) in ["idle", "loaded"].into_iter().enumerate() {
        let mut samples = Vec::with_capacity(ROUNDS as usize);
        if row_index == 1 {
            exact(rpc, control::LOAD_ON)?;
        }
        let start = Instant::now();
        for seq in 0..ROUNDS {
            if start.elapsed() >= ROW_LIMIT {
                break;
            }
            let value = run + row_index as u32 * ROUNDS + seq;
            let woken = rpc.wait_stats().woken;
            let sent = Instant::now();
            let reply = rpc.call_until(&value, sent + CALL_LIMIT);
            let ns = sent.elapsed().as_nanos();
            let wakes = rpc.wait_stats().woken - woken;
            let exact = matches!(reply, Ok(response) if response == value);
            samples.push((value, reply, ns, wakes));
            if !exact {
                break;
            }
        }
        let elapsed_ms = start.elapsed().as_millis();
        let load = rpc.call(&control::LOAD_OFF, CALL_LIMIT);
        let missed = rpc.call(&control::LOAD_MISSED, CALL_LIMIT);
        let mut good = samples.len() == ROUNDS as usize && elapsed_ms < ROW_LIMIT.as_millis();
        for (seq, (value, reply, ns, woken)) in samples.into_iter().enumerate() {
            let rx = reply.map_or_else(|error| format!("error({error})"), |v| format!("{v:08x}"));
            writeln!(
                out,
                "PM_RTT row={name} seq={seq} tx={value:08x} rx={rx} ns={ns} woken={woken}"
            )?;
            good &= rx == format!("{value:08x}") && woken == 1;
        }
        let (load, missed) = (load?, missed?);
        writeln!(
            out,
            "PM_RTT_ROW row={name} elapsed_ms={elapsed_ms} load={load} missed={missed}"
        )?;
        out.flush()?;
        good &= missed == 0
            && if row_index == 0 {
                load == 0
            } else {
                load >= ROUNDS
            };
        println!("PM_RTT_CONSOLE row={name} exact_wakes={}", u8::from(good));
        if !good {
            return Err(format!("{name} RTT row failed; samples retained").into());
        }
    }
    exact(rpc, control::FINISH)?;
    println!("PM_RTT_END generation={generation}");
    Ok(())
}
