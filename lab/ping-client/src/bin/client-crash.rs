//! Linux side of `lab/client-crash`: clients that are killed at random times, and one successor
//! after the other that takes over their endpoints at once. See `lab/client-crash/README.md`.
use ping_protocol::client_crash::{
    BATCH, IMAGE, Numbered, Value, answer, missed, numbered, value, word,
};
use rp1_linux::{Block, Client, Error, Firmware, RingRx, RingTx, Wait};
use rp1_proto::{
    lab,
    note::{Note, SHM_REGION, ShmRegion},
    shm::HEAD,
};
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    os::{fd::AsRawFd, unix::process::ExitStatusExt},
    process::{Child, Command, ExitCode},
    sync::atomic::{AtomicU64, Ordering::SeqCst},
    time::{Duration, Instant},
};

#[allow(dead_code)]
#[path = "l2-startup/page.rs"]
mod page;
use page::Page;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// A client lives for up to this long after it has the first endpoint.
const MAX_LIFE_US: u64 = 3_000;
const LIMIT: Duration = Duration::from_secs(2);

/// Successors that are started ahead.
const QUEUE: u64 = 8;

/// What a client was doing when it ended.
const PHASES: [&str; 5] = ["open", "send", "recv", "block", "call"];

/// The record that all clients share. It outlives each of them.
#[repr(C)]
#[derive(Default)]
struct Record {
    /// Clients that have opened the firmware, and the last one that may take the endpoints.
    ready: AtomicU64,
    gate: AtomicU64,
    /// The client that has the stream.
    holder: AtomicU64,
    stop: AtomicU64,
    phase: AtomicU64,
    rounds: AtomicU64,
    /// The two words above as the last client left them.
    last_phase: AtomicU64,
    last_rounds: AtomicU64,
    /// Messages published. The next one has this number.
    sent: AtomicU64,
    /// Replies taken, up to this number.
    got: AtomicU64,
    /// Set while replies may be released but not yet counted in `got`.
    taking: AtomicU64,
    /// The next receive may start as far as this number, for that reason.
    reach: AtomicU64,
    missed: AtomicU64,
    max_missed: AtomicU64,
    /// The last block begun.
    block: AtomicU64,
    calls: AtomicU64,
    handover_ns: AtomicU64,
}

/// The record's file, mapped until the process ends.
fn record(path: &str, create: bool) -> Result<&'static Record> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .open(path)?;
    if create {
        file.set_len(size_of::<Record>() as u64)?;
    }
    let base = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size_of::<Record>(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if base == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { &*base.cast() })
}

fn now_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

struct Endpoints {
    tx: RingTx<Numbered>,
    rx: RingRx<Numbered>,
    setting: Block<Value>,
    ask: Client<u32, u32>,
}

/// Try until the predecessor's locks are gone. `opened` runs as soon as the stream is held.
fn attach(fw: &Firmware, wait: Wait, opened: impl Fn()) -> Result<Endpoints> {
    let end = Instant::now() + 5 * LIMIT;
    let retry = |error| match error {
        Error::Busy if Instant::now() < end => Ok(()),
        error => Err(error),
    };
    loop {
        match fw.wait_ready_until_with(end, wait) {
            Ok(_) => break,
            Err(error) => retry(error)?,
        }
    }
    let (tx, rx) = loop {
        match fw.channel("stream") {
            Ok(channel) => break channel.split(),
            Err(error) => retry(error)?,
        }
    };
    opened();
    let setting = loop {
        match fw.block("setting") {
            Ok(block) => break block,
            Err(error) => retry(error)?,
        }
    };
    let ask = loop {
        match fw.client("ask") {
            Ok(client) => break client,
            Err(error) => retry(error)?,
        }
    };
    Ok(Endpoints {
        tx,
        rx,
        setting,
        ask,
    })
}

fn receive(rec: &Record, rx: &mut RingRx<Numbered>) -> Result<usize> {
    let mut out = [[0; 3]; BATCH];
    rec.taking.store(1, SeqCst);
    let count = rx.try_recv_into(&mut out)?;
    let mut got = rec.got.load(SeqCst) as u32;
    let mut lost = 0;
    for (i, message) in out[..count].iter().enumerate() {
        let allowed = match i {
            0 => (rec.reach.load(SeqCst) as u32).saturating_sub(got),
            _ => 0,
        };
        lost += missed(got, allowed, message)
            .map_err(|fault| format!("reply {fault:?} allowed={allowed}"))?;
        got = message[0] + 1;
    }
    // First the number, so that a successor does not count the same replies as missed again.
    rec.got.store(got.into(), SeqCst);
    rec.missed.fetch_add(lost.into(), SeqCst);
    rec.max_missed.fetch_max(lost.into(), SeqCst);
    rec.taking.store(0, SeqCst);
    Ok(count)
}

fn send(rec: &Record, tx: &mut RingTx<Numbered>, id: u64) -> Result<()> {
    if (tx.free() as usize) < BATCH {
        return Ok(());
    }
    let first = rec.sent.load(SeqCst) as u32;
    let batch: [_; BATCH] = std::array::from_fn(|i| numbered(first + i as u32, id as u32));
    if tx.send_slice(&batch)? != BATCH {
        return Err("a batch did not fit".into());
    }
    rec.sent.fetch_add(BATCH as u64, SeqCst);
    Ok(())
}

fn client(rec: &Record, id: u64) -> Result<()> {
    // Pairs of clients with and without the interrupt, so that each kind follows each.
    let wait = if id & 2 == 0 { Wait::Poll } else { Wait::Irq };
    let fw = Firmware::open()?;
    rec.ready.fetch_add(1, SeqCst);
    while rec.gate.load(SeqCst) < id {
        std::thread::sleep(Duration::from_micros(20));
    }
    let mut end = attach(&fw, wait, || {
        rec.handover_ns.store(now_ns(), SeqCst);
        // The predecessor ended inside a receive.
        if rec.taking.load(SeqCst) != 0 {
            let from = rec.reach.load(SeqCst).max(rec.got.load(SeqCst));
            rec.reach.store(from + BATCH as u64, SeqCst);
            rec.taking.store(0, SeqCst);
        }
        for (now, last) in [
            (&rec.phase, &rec.last_phase),
            (&rec.rounds, &rec.last_rounds),
        ] {
            last.store(now.swap(0, SeqCst), SeqCst);
        }
        rec.holder.store(id, SeqCst);
    })?;
    loop {
        rec.phase.store(1, SeqCst);
        send(rec, &mut end.tx, id)?;
        rec.phase.store(2, SeqCst);
        receive(rec, &mut end.rx)?;
        rec.phase.store(3, SeqCst);
        let number = rec.block.fetch_add(1, SeqCst) as u32 + 1;
        end.setting.write(&value(number))?;
        if number.is_multiple_of(4) {
            rec.phase.store(4, SeqCst);
            let reply = end.ask.call(&number, LIMIT)?;
            if reply != answer(number) {
                return Err(format!("call {number}: reply {reply:#x}").into());
            }
            rec.calls.fetch_add(1, SeqCst);
        }
        if rec.rounds.fetch_add(1, SeqCst) >= 8 && rec.stop.load(SeqCst) != 0 {
            break;
        }
    }
    // Take every reply that RP1 has sent or will send.
    let (link, _) = Page::open()?;
    let limit = Instant::now() + LIMIT;
    while lab_word(&link, word::NEXT) != rec.sent.load(SeqCst) as u32
        || lab_word(&link, word::RECEIVED) != rec.got.load(SeqCst) as u32
    {
        if Instant::now() > limit {
            return Err("RP1 did not take or answer every message".into());
        }
        receive(rec, &mut end.rx)?;
    }
    Ok(())
}

/// The control: publish a batch that RP1 does not see yet, then put the old `HEAD` back, as if
/// the batch's `HEAD` store had not reached RP1 when the successor reads it.
fn replay(rec: &Record, id: u64) -> Result<()> {
    let fw = Firmware::open()?;
    let mut end = attach(&fw, Wait::Poll, || {})?;
    let (link, _) = Page::open()?;
    let bytes = Page::note()?;
    let note = Note::parse(&bytes).map_err(|e| format!("note: {e:?}"))?;
    let head = note
        .records()
        .filter_map(|record| record.ok().filter(|record| record.kind == SHM_REGION))
        .filter_map(|record| ShmRegion::parse(record.value).ok())
        .find(|region| region.name == "stream-dn")
        .ok_or("no stream-dn")?
        .sram_offset as usize
        + HEAD;
    // Let RP1 go back to sleep.
    std::thread::sleep(Duration::from_millis(5));
    let old = link.read(head);
    for _ in 0..BATCH {
        let number = rec.sent.fetch_add(1, SeqCst) as u32;
        end.tx.__push_without_wake(&numbered(number, id as u32))?;
    }
    let new = link.read(head);
    link.write(head, old)?;
    println!("CRASH_REPLAY head={new} old={old}");
    Ok(())
}

fn lab_word(link: &Page, word: usize) -> u32 {
    link.read(lab::START + 4 * word)
}

/// A client process. It does not outlive the supervisor's handle.
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(path: &str, id: u64, role: &str) -> Result<Process> {
    Ok(Process(
        Command::new(std::env::current_exe()?)
            .args([role, path, &id.to_string()])
            .spawn()?,
    ))
}

/// Wait until `word` reaches `value`, which `process` has to store.
fn wait_for(word: &AtomicU64, value: u64, process: &mut Process, what: &str) -> Result<()> {
    let end = Instant::now() + LIMIT;
    while word.load(SeqCst) != value {
        if let Some(status) = process.0.try_wait()? {
            return Err(format!("client ended before {what} {value}: {status}").into());
        }
        if Instant::now() > end {
            return Err(format!("no {what} {value}").into());
        }
        std::thread::sleep(Duration::from_micros(20));
    }
    Ok(())
}

fn finish(mut process: Process, id: u64) -> Result<()> {
    let status = process.0.wait()?;
    if !status.success() {
        return Err(format!("client {id}: {status}").into());
    }
    Ok(())
}

fn print_rp1(link: &Page, name: &str) -> u32 {
    let word = |word| lab_word(link, word);
    println!(
        "{name} received={} next={} repeats={} max_repeat={} clients={} calls={} open_blocks={} \
         faults={} kind={} expected={} got={}",
        word(word::RECEIVED),
        word(word::NEXT),
        word(word::REPEATS),
        word(word::MAX_REPEAT),
        word(word::CLIENTS),
        word(word::CALLS),
        word(word::OPEN_BLOCKS),
        word(word::FAULTS),
        word(word::KIND),
        word(word::EXPECTED),
        word(word::GOT),
    );
    word(word::FAULTS)
}

fn supervise(kills: u64, seed: u64) -> Result<()> {
    if kills == 0 {
        return Err("KILLS must be at least 1".into());
    }
    Firmware::open()?.wait_ready_until_with(Instant::now() + 15 * LIMIT, Wait::Poll)?;
    let (link, _) = Page::open()?;
    if lab_word(&link, word::IMAGE) != IMAGE {
        return Err("the booted firmware is not client-crash".into());
    }
    if (1..word::COUNT).any(|word| lab_word(&link, word) != 0) {
        return Err("this boot had a run already: start from a new boot".into());
    }
    let path = std::env::temp_dir().join(format!("client-crash-{}", std::process::id()));
    let path = path.to_str().ok_or("temporary path")?;
    let rec = record(path, true)?;
    println!(
        "CRASH_BEGIN kills={kills} seed={seed} batch={BATCH} max_life_us={MAX_LIFE_US} epoch={}",
        link.read(rp1_proto::status::EPOCH)
    );
    let run = run(rec, path, &link, kills, seed);
    let _ = std::fs::remove_file(path);
    run
}

fn run(rec: &Record, path: &str, link: &Page, kills: u64, seed: u64) -> Result<()> {
    let mut random = seed | 1;
    let mut phases = [0u32; PHASES.len()];
    let mut loaded = 0;
    let mut handovers = Vec::with_capacity(kills as usize);
    let mut queue = VecDeque::new();
    rec.gate.store(1, SeqCst);
    let mut holder = spawn(path, 1, "client")?;
    wait_for(&rec.holder, 1, &mut holder, "holder")?;
    for id in 1..=kills {
        // Several at a time: a start takes longer than most lives.
        if queue.is_empty() {
            let last = (id + QUEUE).min(kills + 1);
            for id in id + 1..=last {
                queue.push_back(spawn(path, id, "client")?);
            }
            let newest = queue.back_mut().expect("at least one successor");
            wait_for(&rec.ready, last, newest, "ready")?;
        }
        let mut next = queue.pop_front().expect("a successor");
        rec.gate.store(id + 1, SeqCst);
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        std::thread::sleep(Duration::from_micros(random % MAX_LIFE_US));
        let killed = now_ns();
        holder.0.kill()?;
        let status = holder.0.wait()?;
        if status.signal() != Some(libc::SIGKILL) {
            return Err(format!("client {id} ended by itself: {status}").into());
        }
        wait_for(&rec.holder, id + 1, &mut next, "holder")?;
        handovers.push(rec.handover_ns.load(SeqCst).saturating_sub(killed));
        phases[rec.last_phase.load(SeqCst) as usize] += 1;
        loaded += u32::from(rec.last_rounds.load(SeqCst) != 0);
        holder = next;
    }
    rec.stop.store(1, SeqCst);
    finish(holder, kills + 1)?;
    handovers.sort_unstable();
    print!("CRASH_KILLS kills={} loaded={loaded}", handovers.len());
    for (name, count) in PHASES.iter().zip(phases) {
        print!(" {name}={count}");
    }
    println!(
        " handover_p50_us={} handover_max_us={}",
        handovers[handovers.len() / 2] / 1000,
        handovers[handovers.len() - 1] / 1000
    );
    print_linux(rec);
    if print_rp1(link, "CRASH_RP1") != 0 {
        return Err("RP1 reports a fault".into());
    }

    rec.gate.store(kills + 3, SeqCst);
    finish(spawn(path, kills + 2, "replay")?, kills + 2)?;
    // The control's successor can fail itself, so its status is not judged.
    let status = spawn(path, kills + 3, "client")?.0.wait()?;
    println!(
        "CRASH_CONTROL_CLIENT status={}",
        status.code().unwrap_or(-1)
    );
    print_rp1(link, "CRASH_CONTROL");
    println!("CRASH_END");
    Ok(())
}

fn print_linux(rec: &Record) {
    let word = |word: &AtomicU64| word.load(SeqCst);
    println!(
        "CRASH_LINUX sent={} got={} missed={} max_missed={} blocks={} calls={}",
        word(&rec.sent),
        word(&rec.got),
        word(&rec.missed),
        word(&rec.max_missed),
        word(&rec.block),
        word(&rec.calls),
    );
}

fn execute() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run", kills] => supervise(kills.parse()?, now_ns()),
        ["run", kills, seed] => supervise(kills.parse()?, seed.parse()?),
        ["client", path, id] => client(record(path, false)?, id.parse()?),
        ["replay", path, id] => replay(record(path, false)?, id.parse()?),
        _ => Err("usage: client-crash run KILLS [SEED]".into()),
    }
}

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!(
                "CRASH_ERROR {}: {error}",
                std::env::args().skip(1).collect::<Vec<_>>().join(" ")
            );
            ExitCode::FAILURE
        }
    }
}
