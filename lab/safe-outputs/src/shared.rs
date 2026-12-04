//! The words the two cores share, and the observer of the loopback pins.
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_rt::shared;

/// What the owner does in its loop.
pub const QUIET: u32 = 0;
/// Ask for every offer and drive `duty`.
pub const ARM_DRIVE: u32 = 2;

/// One request at a time, numbered: proc0 writes `mode`, `duty`, `arg` and then
/// `request` (`seq << 8 | op`, release); proc1 runs it to the end, writes `result` and then
/// `done = seq` (release), so a result read after `done` (acquire) is that request's. `ready`
/// (`seq`) tells proc0 that the owner waits for proc0's own stimulus of request `seq`.
pub struct Mailbox {
    pub mode: AtomicU32,
    pub duty: AtomicU32,
    pub arg: AtomicU32,
    pub request: AtomicU32,
    pub done: AtomicU32,
    pub ready: AtomicU32,
    /// TIMER µs (low word) when a core began its own stimulus (a stall, its end).
    pub stimulus_at: AtomicU32,
    pub result: [AtomicU32; RESULT_WORDS],
    /// proc1's observer (it watches while proc0, the monitor core, is stopped).
    pub observer: Edges,
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
/// The words of a request's result.
pub const RESULT_WORDS: usize = 13;
/// The result of a request that did not finish in time.
pub const NO_RESULT: [u32; RESULT_WORDS] = [0; RESULT_WORDS];
#[shared]
pub static MAILBOX: Mailbox = Mailbox {
    mode: AtomicU32::new(QUIET),
    duty: AtomicU32::new(0),
    arg: AtomicU32::new(0),
    request: AtomicU32::new(0),
    done: AtomicU32::new(0),
    ready: AtomicU32::new(0),
    stimulus_at: AtomicU32::new(0),
    result: [const { AtomicU32::new(0) }; RESULT_WORDS],
    observer: Edges::new(),
};

/// The owner trips: result `[trip_at]`.
pub const OP_TRIP: u32 = 1;
/// PRIMASK set for `arg` µs: result `[began, ended]`.
pub const OP_STALL: u32 = 2;
/// W: 1,000 FORCEs each from shared SRAM and ISRAM code: result
/// `[sram_n, sram_min, sram_max, isram_n, isram_min, isram_max, stamp_min, stamp_max]` (cycles of
/// proc1's SysTick stamps; the last two: a stamp pair with nothing between).
pub const OP_FORCE_CYCLES: u32 = 3;
pub const OP_PANIC: u32 = 4;
pub const OP_FAULT: u32 = 5;
/// proc1 waits for proc0's end (`stimulus_at`), watches EN for 200 ms and logs.
pub const OP_WATCH_MONITOR_END: u32 = 6;
/// While Armed: 50 ms of proc1's samples: result `[samples, en_high, out_with_en, max_gap_us]`.
pub const OP_PRESENT: u32 = 7;
/// Capture from before asking for the next offer until 50 ms after EN rose (3 s at most):
/// result `[arm, rose, samples, out_with_en, max_gap_us, rise_at]`.
pub const OP_CAPTURE_NEXT: u32 = 8;
/// Ask for the next offer and trip `arg` µs after asking, sampling EN from before asking until
/// `COLLIDE_WATCH_US` after the trip: result `[arm, asked_at, trip_at, before_trip_at (the last
/// sample before the trip), observed_from, observed_until, samples, max_gap_us (from that sample
/// on), high_samples, last_high_at, release_ran, release_entry, release_end]` (whether a release
/// window ran, its tick's entry and its end, TIMER µs).
pub const OP_ARM_TRIP: u32 = 9;
/// `OP_ARM_TRIP` for the normal window: its capture's gaps are not the collisions'.
pub const OP_ARM_CONTENDED: u32 = 13;
/// How long `OP_ARM_TRIP` samples EN after its trip: 6S.
pub const COLLIDE_WATCH_US: u32 = 30_000;
/// While Armed: wait for proc0 to stop (`ready`, then `stimulus_at`), trip, then store EN's RUN
/// word over the trip's FORCE: result `[over_at, fell, en_high_now]`.
pub const OP_UNACKED: u32 = 10;
/// 1,000 turns of the collision's capture loop, each timed under PRIMASK with this core's
/// SysTick stamps: result `[n, min_cycles, max_cycles]`.
pub const OP_LOOP_CYCLES: u32 = 11;
/// The gaps between proc1's samples in the captures of `arg` (`CAPTURE_*`) so far: result
/// [`Gaps::words`].
pub const OP_GAPS: u32 = 12;
pub const CAPTURE_OLD_DUTY: u32 = 0;
pub const CAPTURE_COLLIDE: u32 = 1;

/// How long the samples of a capture were apart: counts of gaps up to 1, 3, 7, ... 255 µs and
/// above, and the longest.
#[derive(Default)]
pub struct Gaps {
    counts: [u32; 9],
    max: u32,
}
impl Gaps {
    pub fn add(&mut self, gap_us: u32) {
        let bucket = (31 - (gap_us | 1).leading_zeros()).min(8);
        self.counts[bucket as usize] += 1;
        self.max = self.max.max(gap_us);
    }
    pub fn merge(&mut self, other: &Gaps) {
        for (count, more) in self.counts.iter_mut().zip(other.counts) {
            *count += more;
        }
        self.max = self.max.max(other.max);
    }
    pub fn words(&self) -> [u32; 10] {
        let mut words = [self.max; 10];
        words[..9].copy_from_slice(&self.counts);
        words
    }
}

/// proc1's side of a request: the request to run, if a new one came.
pub fn next_request(served: &mut u32) -> Option<(u32, u32)> {
    let request = MAILBOX.request.load(Acquire);
    (request >> 8 != *served).then(|| {
        *served = request >> 8;
        (*served, request & 0xff)
    })
}
/// proc1: publish `result` of request `seq`.
pub fn publish(seq: u32, result: &[u32]) {
    for (word, &value) in MAILBOX.result.iter().zip(result) {
        word.store(value, Relaxed);
    }
    MAILBOX.done.store(seq, Release);
}
/// proc0: the result of request `seq`, once it is done.
pub fn result_of(seq: u32) -> Option<[u32; RESULT_WORDS]> {
    (MAILBOX.done.load(Acquire) == seq).then(|| MAILBOX.result.each_ref().map(|w| w.load(Relaxed)))
}

/// The last rise and fall of EN, as one core's thread saw them at the loopback pad, the
/// samples where the PWM pad was high while EN was high, and the longest time between two
/// samples. One writer: the core it belongs to.
pub struct Edges {
    pub en_high: AtomicU32,
    pub rose: AtomicU32,
    pub fell: AtomicU32,
    pub out_with_en: AtomicU32,
    pub samples: AtomicU32,
    pub max_gap_us: AtomicU32,
    pub last: AtomicU32,
}
impl Edges {
    pub const fn new() -> Self {
        Self {
            en_high: AtomicU32::new(0),
            rose: AtomicU32::new(0),
            fell: AtomicU32::new(0),
            out_with_en: AtomicU32::new(0),
            samples: AtomicU32::new(0),
            max_gap_us: AtomicU32::new(0),
            last: AtomicU32::new(0),
        }
    }
    /// One sample of GPIO22 (PWM) and GPIO23 (EN) through RIO SYNC_IN.
    pub fn sample(&self) {
        let now = now_us();
        let pads = read(RIO_SYNC_IN);
        let en = pads & (1 << 23) != 0;
        let out = pads & (1 << 22) != 0;
        let was = self.en_high.load(Relaxed) != 0;
        if en && !was {
            self.rose.store(now, Relaxed);
        } else if !en && was {
            self.fell.store(now, Relaxed);
        }
        self.en_high.store(u32::from(en), Relaxed);
        if en && out {
            self.out_with_en
                .store(self.out_with_en.load(Relaxed) + 1, Relaxed);
        }
        let gap = now.wrapping_sub(self.last.load(Relaxed));
        if self.samples.load(Relaxed) != 0 && gap > self.max_gap_us.load(Relaxed) {
            self.max_gap_us.store(gap, Relaxed);
        }
        self.last.store(now, Relaxed);
        self.samples.store(self.samples.load(Relaxed) + 1, Relaxed);
    }
    /// By the core that samples.
    pub fn clear_counts(&self) {
        self.out_with_en.store(0, Relaxed);
        self.samples.store(0, Relaxed);
        self.max_gap_us.store(0, Relaxed);
    }
}

const RIO_SYNC_IN: usize = 0x400e_0008;
const TIMER_RAWL: usize = 0x400a_c028;

pub fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
pub fn now_us() -> u32 {
    read(TIMER_RAWL)
}
pub fn since(t: u32) -> u32 {
    now_us().wrapping_sub(t)
}

/// PRIMASK set for `us` µs: the calling core stops. Returns (began, ended).
pub fn stall(us: u32) -> (u32, u32) {
    let began = now_us();
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsid i", options(nostack, preserves_flags));
    }
    while since(began) < us {}
    let ended = now_us();
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsie i", options(nostack, preserves_flags));
    }
    (began, ended)
}
