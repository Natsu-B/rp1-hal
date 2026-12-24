//! The Linux side of `lab/lease`: clients that hold the lease and end in every way a client can,
//! and the driver that ends them.
//!
//! ```text
//! lease hold [--ignore-term] [--disarm-after-us N] [--cpu N] [--control]
//! lease run ROW COUNT      one LEASE_TRIAL line per trial
//! lease records SECONDS    read synthetic trip records, in RP1's order and in the wrong one
//! ```
//!
//! `hold` takes the lease, arms once and feeds with a 50 % set-point every 5 to 12 ms until its
//! end. It never arms again. ROW is one of `kill`, `pause` (SIGSTOP, SIGCONT 300 ms later),
//! `disarm`, `interrupt` (SIGINT), `stop-arming` (SIGSTOP while RP1 prepares the arm, SIGCONT
//! after RP1 released it, ended it and offered the next), `trip` (RP1's owner trips), `hog-short`
//! and `hog-long` (a SCHED_FIFO thread keeps the client's CPU for half the lease and for twice
//! it), `stop-owner`, `stop-monitor` (once per boot) and `control` (the image without a
//! lease). `lab/lease/verify.py` judges the lines together with RP1's.
use rp1_linux::{
    Error, Firmware, Monitor,
    fixture::LabWords,
    lease::{LeaseError, Trip},
};
use rp1_proto::safety::lease::{self, SafeState, State, Word};
use std::{
    io::{BufRead, BufReader, Lines},
    process::{Child, ChildStdout, Command, ExitCode, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

include!("../../../../lease/src/message.rs");
#[path = "../../../../lease/words.rs"]
mod words;

type Any = Box<dyn std::error::Error>;

/// 50 % of the image's PWM period.
const DUTY: u32 = 250_000;
const LEASE_US: u64 = 100_000;
/// The first arm waits for the offer that follows the one `Firmware::lease` cancelled.
const ARM_TIMEOUT: Duration = Duration::from_secs(5);
/// RP1 prints a trip's records in about 0.4 s and drops those of a trip that comes meanwhile.
const REPORT: Duration = Duration::from_millis(900);
const HOG_CPU: usize = 1;
const USAGE: &str = "lease hold [--ignore-term] [--disarm-after-us N] [--cpu N] [--control] | run ROW COUNT | records SECONDS";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["hold", options @ ..] => hold(options),
        ["run", row, count] => match (Row::parse(row), count.parse()) {
            (Some(row), Ok(count)) => run(row, count),
            _ => Err(USAGE.into()),
        },
        ["records", seconds] => match seconds.parse() {
            Ok(seconds) => records(Duration::from_secs(seconds)),
            Err(_) => Err(USAGE.into()),
        },
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("LEASE_ERROR {error}");
            ExitCode::FAILURE
        }
    }
}

/// xorshift, seeded from the clock and the process: phases, not secrets.
struct Random(u64);
impl Random {
    fn new() -> Self {
        let clock = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        Self((clock.as_nanos() as u64 ^ u64::from(std::process::id()) << 32) | 1)
    }
    fn us(&mut self, from: u64, to: u64) -> Duration {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        Duration::from_micros(from + self.0 % (to - from))
    }
}

// ---- the client ------------------------------------------------------------------------------

fn hold(options: &[&str]) -> Result<(), Any> {
    let (mut disarm, mut control) = (None, false);
    let mut options = options.iter();
    while let Some(&option) = options.next() {
        match option {
            // SAFETY: a plain disposition, before any thread exists.
            "--ignore-term" => unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            },
            "--disarm-after-us" => {
                disarm = Some(options.next().ok_or(USAGE)?.parse::<u64>()?);
            }
            "--cpu" => pin(options.next().ok_or(USAGE)?.parse()?)?,
            "--control" => control = true,
            _ => return Err(USAGE.into()),
        }
    }
    let firmware = Firmware::open()?;
    firmware.wait_ready(Duration::from_secs(10))?;
    let mut target = firmware.ring_tx::<Target>("target")?;
    let mut random = Random::new();
    if control {
        println!("LEASE_HOLD armed=0");
        loop {
            target.send(&[0, DUTY])?;
            sleep(random.us(5_000, 12_000));
        }
    }
    let mut lease = firmware.lease()?;
    let arm = match lease.arm(ARM_TIMEOUT) {
        Ok(arm) => arm.number(),
        Err(error) => return ended(error),
    };
    println!("LEASE_HOLD armed={arm}");
    let end = disarm.map(|us| Instant::now() + Duration::from_micros(us));
    loop {
        if end.is_some_and(|end| Instant::now() >= end) {
            lease.disarm()?;
            println!("LEASE_HOLD end=disarmed");
            return Ok(());
        }
        if let Err(error) = target.send(&[arm, DUTY]) {
            return ended(error);
        }
        if let Err(error) = lease.feed() {
            return ended(error);
        }
        sleep(random.us(5_000, 12_000));
    }
}

fn ended(error: Error) -> Result<(), Any> {
    let end = match error {
        Error::Lease(LeaseError::Lost) => "lost".into(),
        Error::Lease(LeaseError::Refused) => "refused".into(),
        other => format!("{other:?}").replace(char::is_whitespace, ""),
    };
    println!("LEASE_HOLD end={end}");
    Ok(())
}

fn check(result: libc::c_int) -> std::io::Result<()> {
    if result < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Keep this thread on `cpu`.
fn pin(cpu: usize) -> std::io::Result<()> {
    // SAFETY: an initialised set of its own size, for this thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        check(libc::sched_setaffinity(0, size_of_val(&set), &set))
    }
}

// ---- the driver ------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Kill,
    Pause,
    Disarm,
    Interrupt,
    StopArming,
    Trip,
    HogShort,
    HogLong,
    StopOwner,
    StopMonitor,
    Control,
}
const ROWS: [(&str, Row); 11] = [
    ("kill", Row::Kill),
    ("pause", Row::Pause),
    ("disarm", Row::Disarm),
    ("interrupt", Row::Interrupt),
    ("stop-arming", Row::StopArming),
    ("trip", Row::Trip),
    ("hog-short", Row::HogShort),
    ("hog-long", Row::HogLong),
    ("stop-owner", Row::StopOwner),
    ("stop-monitor", Row::StopMonitor),
    ("control", Row::Control),
];
impl Row {
    fn parse(name: &str) -> Option<Self> {
        Some(ROWS.iter().find(|row| row.0 == name)?.1)
    }
    fn name(self) -> &'static str {
        ROWS.iter().find(|row| row.1 == self).unwrap().0
    }
}

/// RP1's commands through the lab words.
struct Commands {
    words: LabWords,
    seq: u32,
}
impl Commands {
    fn open() -> Result<Self, Any> {
        let words = LabWords::open()?;
        let seq = words.read(words::COMMAND)? >> 8 & 0xff;
        Ok(Self { words, seq })
    }
    /// Send `op` and return the answer's value.
    fn send(&mut self, op: u32) -> Result<u32, Any> {
        self.seq = self.seq % 255 + 1;
        self.words.write(words::COMMAND, self.seq << 8 | op)?;
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            let reply = self.words.read(words::REPLY)?;
            if reply >> 24 == self.seq {
                return Ok(reply & 0x00ff_ffff);
            }
            if Instant::now() >= end {
                return Err("RP1 did not answer a command".into());
            }
            sleep(Duration::from_micros(200));
        }
    }
}

/// A `hold` process and its lines.
struct Client {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}
impl Client {
    fn start(options: &[String]) -> Result<Self, Any> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("hold")
            .args(options)
            .stdout(Stdio::piped())
            .spawn()?;
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Ok(Self { child, lines })
    }
    /// The value of the client's next line, which must have `key`.
    fn line(&mut self, key: &str) -> Result<String, Any> {
        let line = self.lines.next().ok_or("the client ended early")??;
        let value = line
            .strip_prefix("LEASE_HOLD ")
            .and_then(|rest| rest.strip_prefix(key))
            .and_then(|rest| rest.strip_prefix('='));
        Ok(value.ok_or(format!("client: {line}"))?.into())
    }
    fn signal(&self, signal: libc::c_int) -> std::io::Result<()> {
        // SAFETY: the child is not reaped before `wait`.
        check(unsafe { libc::kill(self.child.id() as libc::pid_t, signal) })
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn state(link: &rp1_linux::fixture::LinkWords) -> Result<SafeState, Any> {
    let word = link.read(Word::SafeState.offset())?;
    SafeState::decode(word).map_err(|error| format!("SAFE_STATE {error:?}").into())
}

fn until(limit: Duration, mut done: impl FnMut() -> Result<bool, Any>) -> Result<bool, Any> {
    let end = Instant::now() + limit;
    while !done()? {
        if Instant::now() >= end {
            return Ok(false);
        }
        sleep(Duration::from_micros(500));
    }
    Ok(true)
}

fn run(row: Row, count: u32) -> Result<(), Any> {
    println!("LEASE_PLAN row={} count={count}", row.name());
    let mut random = Random::new();
    for n in 1..=count {
        if row == Row::Control {
            control(n)?;
        } else {
            trial(row, n, &mut random)?;
        }
    }
    println!("LEASE_END row={} count={count}", row.name());
    Ok(())
}

fn trial(row: Row, n: u32, random: &mut Random) -> Result<(), Any> {
    let options = match row {
        Row::Disarm => {
            let after = random.us(100_000, 300_000).as_micros();
            vec!["--disarm-after-us".into(), after.to_string()]
        }
        Row::HogShort | Row::HogLong => vec!["--cpu".into(), HOG_CPU.to_string()],
        _ => vec![],
    };
    let link = rp1_linux::fixture::LinkWords::open()?;
    let mut client = Client::start(&options)?;
    if row == Row::StopArming {
        // The client asked for the arm when RP1 prepares it.
        let mut asked = SafeState::decode(0).unwrap();
        let limit = ARM_TIMEOUT + Duration::from_secs(10);
        if !until(limit, || {
            asked = state(&link)?;
            Ok(asked.state == State::Preparing)
        })? {
            return Err("no arm was prepared".into());
        }
        client.signal(libc::SIGSTOP)?;
        // Prepared, released, expired, and the next arm offered (1 s after this one's offer).
        sleep(Duration::from_millis(1_500));
        let offered = state(&link)?;
        client.signal(libc::SIGCONT)?;
        let end = client.line("end")?;
        client.child.wait()?;
        // A second release by the same call would come within its preparation.
        sleep(REPORT);
        let next = u32::from(offered.state == State::Idle && offered.arm == asked.arm + 1);
        println!(
            "LEASE_TRIAL row={} n={n} arm={} end={end} next={next} {}",
            row.name(),
            asked.arm,
            trip()
        );
        return Ok(());
    }
    let arm: u32 = client.line("armed")?.parse()?;
    if arm == 0 {
        return Err("the client holds no lease".into());
    }
    if row != Row::Disarm {
        sleep(random.us(100_000, 300_000));
    }
    let mut more = String::new();
    let end = match row {
        Row::Kill | Row::Interrupt => {
            let signal = if row == Row::Kill {
                libc::SIGKILL
            } else {
                libc::SIGINT
            };
            client.signal(signal)?;
            use std::os::unix::process::ExitStatusExt;
            match client.child.wait()?.signal() {
                Some(got) if got == signal => "killed".into(),
                got => format!("signal:{got:?}"),
            }
        }
        Row::Pause => {
            client.signal(libc::SIGSTOP)?;
            sleep(Duration::from_millis(300));
            client.signal(libc::SIGCONT)?;
            client.line("end")?
        }
        Row::Disarm => client.line("end")?,
        Row::Trip => {
            Commands::open()?.send(words::OP_TRIP)?;
            client.line("end")?
        }
        Row::StopOwner | Row::StopMonitor => {
            let op = if row == Row::StopOwner {
                words::OP_STOP_OWNER
            } else {
                words::OP_STOP_MONITOR
            };
            Commands::open()?.send(op)?;
            client.line("end")?
        }
        Row::HogShort | Row::HogLong => {
            let mut commands = Commands::open()?;
            commands.send(words::OP_GAP)?;
            let us = if row == Row::HogShort {
                LEASE_US / 2
            } else {
                LEASE_US * 2
            };
            std::thread::spawn(move || hog(Duration::from_micros(us)))
                .join()
                .unwrap()?;
            // The client feeds again, or learns of its end, within its next period.
            sleep(Duration::from_millis(30));
            let gap = commands.send(words::OP_GAP)?;
            let held = state(&link)?
                == SafeState {
                    arm,
                    state: State::Armed,
                };
            more = format!(" gap={gap} held={}", u32::from(held));
            if held {
                client.signal(libc::SIGKILL)?;
                client.child.wait()?;
                "killed".into()
            } else {
                client.line("end")?
            }
        }
        Row::StopArming | Row::Control => unreachable!(),
    };
    let armed = SafeState {
        arm,
        state: State::Armed,
    };
    let left = until(Duration::from_secs(1), || Ok(state(&link)? != armed))?;
    sleep(REPORT);
    println!(
        "LEASE_TRIAL row={} n={n} arm={arm} end={end}{more} left={} {}",
        row.name(),
        u32::from(left),
        trip()
    );
    Ok(())
}

/// Linux's view of the last trip.
fn trip() -> String {
    match Monitor::open().and_then(|monitor| monitor.trip()) {
        Ok(Some(Trip {
            arm,
            raw_reason,
            at_us,
            ..
        })) => format!("trip={arm} reason={raw_reason} at={at_us}"),
        Ok(None) => "trip=0 reason=0 at=0".into(),
        Err(error) => format!("trip=error:{error:?}").replace(char::is_whitespace, ""),
    }
}

/// Keep [`HOG_CPU`] from every ordinary thread for `time`.
fn hog(time: Duration) -> std::io::Result<()> {
    pin(HOG_CPU)?;
    // SAFETY: plain scheduling parameters, for this thread.
    unsafe {
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = 50;
        check(
            libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_FIFO, &param) as libc::c_int,
        )?;
    }
    let start = Instant::now();
    while start.elapsed() < time {
        std::hint::spin_loop();
    }
    Ok(())
}

/// The image without a lease: its outputs run on after the client's death.
fn control(n: u32) -> Result<(), Any> {
    let mut client = Client::start(&["--control".into()])?;
    client.line("armed")?;
    sleep(Duration::from_secs(2));
    client.signal(libc::SIGKILL)?;
    client.child.wait()?;
    println!("LEASE_TRIAL row=control n={n} end=killed");
    // RP1 looks at its outputs 5 s after the last set-point, for 1 s.
    sleep(Duration::from_secs(8));
    Ok(())
}

// ---- the order of the trip record ----------------------------------------------------------------

/// The synthetic record in the lab words, read as the real one is.
struct Records<'a>(&'a LabWords, Option<Error>);
impl lease::Link for Records<'_> {
    fn load(&mut self, word: Word) -> u32 {
        let index = match word {
            Word::SafeState => 0,
            Word::TripArm => 1,
            Word::TripReason => 2,
            Word::TripAtLow => 3,
            Word::TripAtHigh => 4,
            Word::Lease => unreachable!(),
        };
        self.0.read(words::RECORD[index]).unwrap_or_else(|error| {
            self.1 = Some(error);
            u32::MAX
        })
    }
    fn store(&mut self, _: Word, _: u32) {}
}

/// Every field of a synthetic record is a function of its arm.
fn whole(trip: &lease::Trip) -> bool {
    let low = trip.arm.wrapping_mul(0x9e37_79b9);
    u32::from(trip.raw_reason) == trip.arm % 7 + 1
        && trip.at == u64::from(!low) << 32 | u64::from(low)
}

fn records(time: Duration) -> Result<(), Any> {
    let mut commands = Commands::open()?;
    for (order, op) in [
        ("rp1", words::OP_RECORDS),
        ("arm-last", words::OP_RECORDS_MISORDERED),
    ] {
        // Leave no record of the other order.
        commands.send(words::OP_GAP)?;
        commands.send(op)?;
        sleep(Duration::from_millis(10));
        let (mut reads, mut incomplete, mut mixed, mut distinct, mut last) =
            (0u64, 0u64, 0u64, 0u64, 0);
        let start = Instant::now();
        while start.elapsed() < time {
            for _ in 0..1_000 {
                let mut link = Records(&commands.words, None);
                let read = lease::read_trip(&mut link);
                if let Some(error) = link.1 {
                    return Err(error.into());
                }
                reads += 1;
                match read {
                    Ok(Some(trip)) => {
                        mixed += u64::from(!whole(&trip));
                        distinct += u64::from(trip.arm != last);
                        last = trip.arm;
                    }
                    Ok(None) => {}
                    Err(lease::TripError::Incomplete) => incomplete += 1,
                    Err(error) => return Err(format!("{error:?}").into()),
                }
            }
        }
        println!(
            "LEASE_RECORDS order={order} reads={reads} distinct={distinct} incomplete={incomplete} mixed={mixed}"
        );
    }
    commands.send(words::OP_GAP)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_has_one_name() {
        for (name, row) in ROWS {
            assert_eq!(Row::parse(name), Some(row));
            assert_eq!(row.name(), name);
        }
        assert_eq!(Row::parse("other"), None);
    }

    #[test]
    fn a_mixed_record_is_seen() {
        let low = 7u32.wrapping_mul(0x9e37_79b9);
        let mut trip = lease::Trip {
            arm: 7,
            reason: None,
            raw_reason: 1,
            at: u64::from(!low) << 32 | u64::from(low),
        };
        assert!(whole(&trip));
        trip.raw_reason = 2;
        assert!(!whole(&trip));
        trip.raw_reason = 1;
        trip.at += 1;
        assert!(!whole(&trip));
    }

    #[test]
    fn random_stays_in_its_range() {
        let mut random = Random::new();
        for _ in 0..1_000 {
            let us = random.us(5_000, 12_000).as_micros();
            assert!((5_000..12_000).contains(&us));
        }
    }
}
