use super::{CALL_TIMEOUT, Result, commands};
use rp1_linux::Client;
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

const WIDTH: usize = 640;
const HEIGHT: usize = 480;
const CHANNELS: usize = 3;
const FPS: u64 = 30;
const FRAMES: usize = 60 * FPS as usize;
const LOAD_CPUS: [usize; 3] = [0, 1, 3];
const WINDOW: Duration = Duration::from_secs(60);
const LOAD_PERIOD: Duration = Duration::from_millis(100);
const LOAD_ACTIVE: Duration = Duration::from_millis(76);

pub fn run(client: &mut Client<u32, u32>) -> Result<()> {
    let mut p99 = [0; 2];
    for (index, mode) in [commands::CONTROL_NO_IPC, commands::CONTROL_IPC]
        .into_iter()
        .enumerate()
    {
        let start = Instant::now() + Duration::from_millis(200);
        let before = cpu_times()?;
        let end = start + WINDOW;
        let (mut samples, calls) = std::thread::scope(|threads| -> Result<_> {
            let spawn = || std::thread::Builder::new().stack_size(128 * 1024);
            let image = spawn().spawn_scoped(threads, move || image_worker(start))?;
            let mut workers = Vec::new();
            for (index, cpu) in LOAD_CPUS.into_iter().enumerate() {
                let phase = LOAD_PERIOD * index as u32 / LOAD_CPUS.len() as u32;
                workers.push(
                    spawn().spawn_scoped(threads, move || load_worker(cpu, start + phase, end))?,
                );
            }
            sleep_until(start);
            assert_eq!(client.call(&mode, CALL_TIMEOUT)?, mode);
            let mut calls = 0;
            if mode == commands::CONTROL_IPC {
                let mut next = start;
                while Instant::now() < end {
                    assert_eq!(client.call(&calls, CALL_TIMEOUT)?, calls);
                    calls += 1;
                    next += Duration::from_millis(1);
                    sleep_until(next);
                }
            } else {
                sleep_until(end);
            }
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| "background image worker panicked")?
                    .map_err(std::io::Error::from_raw_os_error)?;
            }
            let samples = image
                .join()
                .map_err(|_| "image worker panicked")?
                .map_err(std::io::Error::from_raw_os_error)?;
            Ok((samples, calls))
        })?;
        let after = cpu_times()?;
        for (index, cpu) in LOAD_CPUS.into_iter().enumerate() {
            let (before_total, before_busy) = before[index];
            let (after_total, after_busy) = after[index];
            let total = after_total - before_total;
            let busy = after_busy - before_busy;
            println!("LWC_LOAD_CPU mode={mode} cpu={cpu} busy={busy} total={total}");
            assert!(total != 0 && busy * 100 >= total * 70);
        }
        for (frame, ns) in samples.iter().enumerate() {
            println!("LWC_FRAME mode={mode} frame={frame} ns={ns}");
        }
        samples.sort_unstable();
        p99[index] = samples[(samples.len() * 99).div_ceil(100) - 1];
        println!(
            "LWC_FRAME_SUMMARY mode={mode} n={} p99_ns={} calls={calls}",
            samples.len(),
            p99[index]
        );
        assert_eq!(samples.len(), FRAMES);
        // Leave time for RP1 to finish the last interrupt and print its summary.
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(p99[1] * 100 <= p99[0] * 105, "frame p99 {p99:?}");
    Ok(())
}

fn sleep_until(end: Instant) {
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
}

fn image_worker(start: Instant) -> std::result::Result<Vec<u128>, i32> {
    sched_other()?;
    let mut frame = Frame::new();
    let mut samples = Vec::with_capacity(FRAMES);
    for index in 0..FRAMES {
        let release = start + Duration::from_nanos(index as u64 * 1_000_000_000 / FPS);
        sleep_until(release);
        frame.process();
        samples.push(release.elapsed().as_nanos());
    }
    Ok(samples)
}

fn sched_other() -> std::result::Result<(), i32> {
    let param: libc::sched_param = unsafe { std::mem::zeroed() };
    let errno =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_OTHER, &param) };
    if errno == 0 { Ok(()) } else { Err(errno) }
}

fn load_worker(cpu: usize, start: Instant, end: Instant) -> std::result::Result<(), i32> {
    sched_other()?;
    let mut mask = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    unsafe { libc::CPU_SET(cpu, &mut mask) };
    let errno =
        unsafe { libc::pthread_setaffinity_np(libc::pthread_self(), size_of_val(&mask), &mask) };
    if errno != 0 {
        return Err(errno);
    }
    let mut frame = Frame::new();
    let mut release = start;
    // Stagger the idle portions to keep sustained memory load without running
    // all three housekeeping cores continuously between measurement phases.
    while release < end {
        sleep_until(release);
        let active_end = (release + LOAD_ACTIVE).min(end);
        while Instant::now() < active_end {
            frame.process();
        }
        release += LOAD_PERIOD;
    }
    Ok(())
}

struct Frame {
    input: Vec<u8>,
    output: Vec<i16>,
    seed: u32,
}

impl Frame {
    fn new() -> Self {
        Self {
            input: vec![0; WIDTH * HEIGHT * CHANNELS],
            output: vec![0; WIDTH * HEIGHT * CHANNELS],
            seed: 1,
        }
    }

    fn process(&mut self) {
        for byte in &mut self.input {
            self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (self.seed >> 24) as u8;
        }
        filter(&self.input, &mut self.output);
        black_box(&self.output);
    }
}

fn cpu_times() -> Result<[(u64, u64); LOAD_CPUS.len()]> {
    let stat = std::fs::read_to_string("/proc/stat")?;
    let mut times = [(0, 0); LOAD_CPUS.len()];
    for (index, cpu) in LOAD_CPUS.into_iter().enumerate() {
        let label = format!("cpu{cpu}");
        let line = stat
            .lines()
            .find(|line| line.split_whitespace().next() == Some(label.as_str()))
            .ok_or("missing per-CPU counters")?;
        let counters = line
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let [_, _, _, idle, iowait, _, _, _] = counters.as_slice() else {
            return Err("short per-CPU counters".into());
        };
        let total: u64 = counters.iter().sum();
        times[index] = (total, total - idle - iowait);
    }
    Ok(times)
}

#[inline(never)]
fn filter(input: &[u8], output: &mut [i16]) {
    const STRIDE: usize = WIDTH * CHANNELS;
    for (row, out) in (1..HEIGHT - 1).zip(output.as_chunks_mut::<STRIDE>().0.iter_mut().skip(1)) {
        let above = &input[(row - 1) * STRIDE..row * STRIDE];
        let middle = &input[row * STRIDE..(row + 1) * STRIDE];
        let below = &input[(row + 1) * STRIDE..(row + 2) * STRIDE];
        for i in CHANNELS..STRIDE - CHANNELS {
            // Three independent 3x3 integer feature planes.
            let j = CHANNELS;
            let edge =
                i16::from(above[i - j]) + 2 * i16::from(middle[i - j]) + i16::from(below[i - j])
                    - i16::from(above[i + j])
                    - 2 * i16::from(middle[i + j])
                    - i16::from(below[i + j]);
            let smooth = i16::from(above[i]) + 2 * i16::from(middle[i]) + i16::from(below[i]);
            out[i] = edge + smooth;
        }
    }
}
