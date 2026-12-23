//! Everything around the trials: arguments, the link's startup, the log, the heartbeat and the
//! memory load.
use crate::plan::Shape;
use crate::shared::{Memory, Shared};
use crate::successor::Successor;
use crate::system::{die_with_parent, pin};
use crate::worker::{self, Role};
use rp1_proto::note::{FIRMWARE, Note, SHM_REGION, ShmKind, ShmRegion, Writer};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, ExitCode},
    sync::atomic::Ordering::{Acquire, Relaxed, Release},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SUBSET: &str = "bar2-keep";
const NOTE: &str = "/sys/firmware/devicetree/base/rp1-firmware/rp1,note";
const HEARTBEAT: Duration = Duration::from_secs(1);
/// Bytes of one trial in `records.bin`, rounded up.
const RECORD_BYTES: u32 = 100;
/// Milliseconds per trial on a CM5 (HW): of a pilot, and rounded up of a whole run.
const TRIAL_MS: [u32; 2] = [7, 10];

pub fn main(args: &[String]) -> Result<ExitCode> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["worker", role, fd] => {
            die_with_parent();
            let shared = Memory::inherited(fd.parse()?)?;
            let found = Role::ALL.iter().find(|(_, name)| *name == role);
            let (role, _) = found.ok_or("unknown role")?;
            Ok(ExitCode::from(worker::run(*role, &shared) as u8))
        }
        ["successor", fd] => {
            die_with_parent();
            let fd = fd.parse()?;
            let shared = Memory::inherited(fd)?;
            Ok(ExitCode::from(u8::from(
                !Successor::new(&shared, fd)?.run(),
            )))
        }
        ["load", fd] => {
            die_with_parent();
            let shared = Memory::inherited(fd.parse()?)?;
            load(&shared);
            Ok(ExitCode::SUCCESS)
        }
        ["expect", ..] => {
            println!("{}", expect(Options::parse(&words[1..])?.shape));
            Ok(ExitCode::SUCCESS)
        }
        ["run", ..] => run(&Options::parse(&words[1..])?),
        _ => Err(
            "usage: takeover-q-client expect|run --subset bar2-keep [--dir DIR --commit SHA \
                  --image SHA256 --note SHA256] [--units N --controls N]"
                .into(),
        ),
    }
}

struct Options<'a> {
    values: HashMap<&'a str, &'a str>,
    fake: bool,
    shape: Shape,
}
impl<'a> Options<'a> {
    fn parse(words: &[&'a str]) -> Result<Self> {
        let mut values = HashMap::new();
        let mut fake = false;
        let mut words = words.iter();
        while let Some(&word) = words.next() {
            match word {
                "--fake" if cfg!(feature = "fake") => fake = true,
                "--subset" | "--dir" | "--commit" | "--image" | "--note" | "--units"
                | "--controls" => {
                    let value = words
                        .next()
                        .ok_or_else(|| format!("{word} needs a value"))?;
                    if values.insert(word, *value).is_some() {
                        return Err(format!("{word} is repeated").into());
                    }
                }
                _ => return Err(format!("unknown argument {word}").into()),
            }
        }
        match values.get("--subset") {
            Some(&SUBSET) => {}
            Some(other) => {
                return Err(format!(
                    "subset {other} is not implemented; only {SUBSET} is (Q1 and Q2 on BAR2, \
                     keep, with K0, K1a and K1b)"
                )
                .into());
            }
            None => return Err(format!("name the subset: --subset {SUBSET}").into()),
        }
        let mut shape = Shape::FULL;
        for (name, value) in [
            ("--units", &mut shape.units),
            ("--controls", &mut shape.controls),
        ] {
            if let Some(text) = values.get(name) {
                *value = text.parse()?;
                if !(1..=2_000).contains(value) {
                    return Err(format!("{name} must be 1 to 2000").into());
                }
            }
        }
        Ok(Self {
            values,
            fake,
            shape,
        })
    }
    fn get(&self, name: &str) -> Result<&'a str> {
        let value = self.values.get(name);
        Ok(value.ok_or_else(|| format!("{name} is missing"))?)
    }
    /// A hash in `len` lowercase hex digits.
    fn hash(&self, name: &str, len: usize) -> Result<&'a str> {
        let value = self.get(name)?;
        let hex = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if value.len() != len || !value.bytes().all(hex) {
            return Err(format!("{name} must be {len} lowercase hex digits").into());
        }
        Ok(value)
    }
}

fn expect(shape: Shape) -> String {
    let trials = shape.slots();
    let [low, high] = TRIAL_MS.map(|ms| (u64::from(trials) * u64::from(ms)).div_ceil(60_000));
    format!(
        "TQ EXPECT run={SUBSET} boots=1 trials={trials} minutes={low}..{high} evidence=HW log_bytes={}",
        trials * RECORD_BYTES
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Check that the booted image is the named one, start the link, and pass on where the lanes
/// and the block are.
fn start_link(shared: &Shared, commit: &str, note_hash: &str) -> Result<()> {
    let bytes = fs::read(NOTE)?;
    if hex(&Sha256::digest(&bytes)) != note_hash {
        return Err("the booted firmware is another image: its note has another hash".into());
    }
    let note = Note::parse(&bytes).map_err(|e| format!("note: {e:?}"))?;
    let firmware = note
        .get(FIRMWARE)
        .ok_or("the note names no firmware")?
        .value;
    let name = firmware.get(1..1 + usize::from(firmware[0]));
    let source = firmware
        .len()
        .checked_sub(52)
        .map(|at| hex(&firmware[at..at + 20]));
    if name != Some(b"takeover-q") || source.as_deref() != Some(commit) {
        return Err("the booted firmware is not takeover-q of this commit".into());
    }
    if note.lab().is_none() {
        return Err("the note reserves no LAB window".into());
    }
    let regions = note
        .records()
        .filter_map(|record| record.ok().filter(|record| record.kind == SHM_REGION))
        .map(|record| ShmRegion::parse(record.value).map_err(|e| format!("region: {e:?}")))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let [lanes, block] = &regions[..] else {
        return Err("the note must have two regions".into());
    };
    let linux_block = ShmKind::Block {
        writer: Writer::Linux,
    };
    if (lanes.name, lanes.kind) != ("scratch", ShmKind::RingToRp1)
        || usize::from(lanes.sram_len) < crate::nodes::LANES_LEN
        || !lanes.sram_offset.is_multiple_of(8)
        || (block.name, block.kind) != ("q", linux_block)
        || block.elem_size != 32
    {
        return Err("the regions are not those of takeover-q".into());
    }
    let job = &shared.job;
    job.lanes.store(lanes.sram_offset.into(), Relaxed);
    job.block_offset.store(block.ddr_offset, Relaxed);
    job.block_len.store(block.ddr_len, Relaxed);

    let link = rp1_linux::Firmware::open()?;
    let end = Instant::now() + Duration::from_secs(30);
    link.wait_ready_until_with(end, rp1_linux::Wait::Poll)?;
    Ok(())
}

/// The other processes of the run. Dropping it kills S's whole process group.
struct Processes {
    successor: Child,
    load: Child,
}
impl Drop for Processes {
    fn drop(&mut self) {
        // Workers that S left behind are in its group, which exists as long as one of them does.
        unsafe { libc::kill(-(self.successor.id() as i32), libc::SIGKILL) };
        for child in [&mut self.successor, &mut self.load] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Log {
    text: File,
    records: File,
    buffer: Vec<u8>,
    trials: u64,
}
impl Log {
    fn line(&mut self, line: &str) -> Result<()> {
        println!("{line}");
        Ok(writeln!(self.text, "{line}")?)
    }
    fn drain(&mut self, shared: &Shared) -> Result<()> {
        self.buffer.clear();
        while shared.records.pop(&mut self.buffer) {
            self.trials += 1;
        }
        self.records.write_all(&self.buffer)?;
        loop {
            self.buffer.clear();
            if !shared.lines.pop(&mut self.buffer) {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&self.buffer).into_owned();
            self.line(&line)?;
        }
    }
}

fn run(options: &Options<'_>) -> Result<ExitCode> {
    let dir = Path::new(options.get("--dir")?);
    let commit = options.hash("--commit", 40)?;
    let image = options.hash("--image", 64)?;
    let note = options.hash("--note", 64)?;
    if std::thread::available_parallelism()?.get() != 4 {
        return Err("the plan needs exactly four usable CPUs".into());
    }
    // One run, one directory: a run that broke off cannot be continued or replaced here.
    fs::create_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut log = Log {
        text: File::create_new(dir.join("boot.txt"))?,
        records: File::create_new(dir.join("records.bin"))?,
        buffer: Vec::new(),
        trials: 0,
    };
    println!("{}", expect(options.shape));

    let shared = Memory::create()?;
    #[cfg(feature = "fake")]
    let _fake = options
        .fake
        .then(|| crate::fake::Fake::start(&shared))
        .transpose()?;
    if !options.fake {
        start_link(&shared, commit, note)?;
    }
    let mut seed = [0; 8];
    std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut seed)?;
    let seed = u64::from_le_bytes(seed);
    let job = &shared.job;
    job.seed.store(seed, Relaxed);
    job.units.store(options.shape.units, Relaxed);
    job.controls.store(options.shape.controls, Relaxed);

    // A run on ordinary memory or of another size never counts, and its log says so.
    let kind = match (options.fake, options.shape == Shape::FULL) {
        (true, _) => "-fake",
        (false, true) => "",
        (false, false) => "-pilot",
    };
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?;
    log.line(&format!(
        "TQ RUN run={SUBSET}{kind} boot=1 seed={seed:016x} commit={commit} client={} image={image} note={note} kernel={} page={} units={} controls={}",
        hex(&Sha256::digest(fs::read("/proc/self/exe")?)),
        kernel.trim(),
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) },
        options.shape.units,
        options.shape.controls,
    ))?;

    let fd = shared.fd().to_string();
    let start = |role: &str| {
        Command::new("/proc/self/exe")
            .args([role, &fd])
            .process_group(0)
            .spawn()
    };
    let mut processes = Processes {
        load: start("load")?,
        successor: start("successor")?,
    };
    let begin = Instant::now();
    let (mut beat, mut beaten, mut told) = (0, begin, begin);
    let ended = loop {
        let ended = processes.successor.try_wait()?;
        log.drain(&shared)?;
        if ended.is_some() {
            break ended;
        }
        let now = shared.heartbeat.load(Relaxed);
        if now != beat || shared.running.load(Acquire) == 0 {
            (beat, beaten) = (now, Instant::now());
        } else if beaten.elapsed() > HEARTBEAT {
            break None;
        }
        if told.elapsed() > Duration::from_secs(30) {
            told = Instant::now();
            progress(&log, &shared, options.shape, begin);
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    drop(processes);
    log.drain(&shared)?;
    progress(&log, &shared, options.shape, begin);
    let code = ended.and_then(|status| status.code());
    if !matches!(code, Some(0 | 1)) {
        // S is gone without a report of its own.
        let text = if ended.is_none() {
            "no_heartbeat"
        } else {
            "successor_ended"
        };
        log.line(&format!(
            "TQ STOP boot=1 trial={} why=supervisor text={text}",
            log.trials + 1
        ))?;
        log.line(&format!(
            "TQ BOOT boot=1 trials={} boundary_last=none verdict=UNQUALIFIED",
            log.trials
        ))?;
    }
    log.text.sync_all()?;
    log.records.sync_all()?;
    Ok(ExitCode::from(u8::from(code != Some(0))))
}

fn progress(log: &Log, shared: &Shared, shape: Shape, begin: Instant) {
    let each = begin.elapsed().as_secs_f64() / log.trials.max(1) as f64;
    let left = (f64::from(shape.slots()) - log.trials as f64).max(0.0);
    eprintln!(
        "takeover-q: {} trials, {:.2} ms each, about {:.0} min left, load copied {} MiB",
        log.trials,
        each * 1e3,
        left * each / 60.0,
        shared.load_mib.load(Relaxed),
    );
}

/// One memory-copy thread per CPU while S asks for load, at the lowest priority: the trials
/// compete with it for the memory but still meet their time limits.
fn load(shared: &Shared) {
    const LEN: usize = 8 << 20;
    const STEP: usize = 1 << 20;
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
    std::thread::scope(|scope| {
        for (cpu, seen) in shared.load_seen.iter().enumerate() {
            let (wanted, copied) = (&shared.load, &shared.load_mib);
            scope.spawn(move || {
                let _ = pin(cpu as u8);
                let source = vec![cpu as u8 + 1; LEN];
                let mut target = vec![0; LEN];
                let mut at = 0;
                loop {
                    let on = wanted.load(Acquire);
                    seen.store(on, Release);
                    if on == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    target[at..at + STEP].copy_from_slice(&source[at..at + STEP]);
                    std::hint::black_box(&mut target);
                    copied.fetch_add(1, Relaxed);
                    at = (at + STEP) % LEN;
                }
            });
        }
    });
}
