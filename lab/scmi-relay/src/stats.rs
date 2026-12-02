//! One core's batch statistics in shared SRAM: written only by that core's wrapper, read by
//! proc0 between batches. Plain loads and stores (no exclusive access on shared SRAM).
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

/// Cycles per histogram bin: proc0's relay, proc1's server.
pub const BIN: [u32; 2] = [4, 32];
const BINS: usize = 256;
/// Spans that started in the last 1 ms; more is counted in `lost`.
const WINDOW: usize = 128;
const WINDOW_US: u32 = 1_000;

#[repr(C)]
pub struct Stats {
    active: AtomicU32,
    bin: AtomicU32,
    entries: AtomicU32,
    busy: AtomicU32,
    max: AtomicU32,
    /// The largest sum of spans that started within 1 ms of each other, and when.
    occ_max: AtomicU32,
    occ_at_us: AtomicU32,
    lost: AtomicU32,
    sum: AtomicU32,
    head: AtomicU32,
    tail: AtomicU32,
    starts: [AtomicU32; WINDOW],
    spans: [AtomicU32; WINDOW],
    hist: [AtomicU32; BINS],
}

pub struct Batch {
    pub entries: u32,
    pub busy: u32,
    pub max: u32,
    pub occ_max: u32,
    pub occ_at_us: u32,
    pub lost: u32,
}

fn bump(word: &AtomicU32, by: u32) {
    word.store(word.load(Relaxed).wrapping_add(by), Relaxed);
}

impl Stats {
    pub const fn new(bin: u32) -> Self {
        Self {
            active: AtomicU32::new(0),
            bin: AtomicU32::new(bin),
            entries: AtomicU32::new(0),
            busy: AtomicU32::new(0),
            max: AtomicU32::new(0),
            occ_max: AtomicU32::new(0),
            occ_at_us: AtomicU32::new(0),
            lost: AtomicU32::new(0),
            sum: AtomicU32::new(0),
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            starts: [const { AtomicU32::new(0) }; WINDOW],
            spans: [const { AtomicU32::new(0) }; WINDOW],
            hist: [const { AtomicU32::new(0) }; BINS],
        }
    }

    /// One handler entry that started at `at` (TIMER µs) and took `span` cycles.
    #[inline(always)]
    pub fn record(&self, busy: bool, at: u32, span: u32) {
        if self.active.load(Acquire) == 0 {
            return;
        }
        bump(&self.entries, 1);
        bump(&self.busy, u32::from(busy));
        if span > self.max.load(Relaxed) {
            self.max.store(span, Relaxed);
        }
        // The histogram holds the entries that found a request; `max` and the occupancy take
        // every entry, so an empty entry neither dilutes the percentiles nor escapes the sums.
        if busy {
            let bin = (span / self.bin.load(Relaxed)).min(BINS as u32 - 1) as usize;
            bump(&self.hist[bin], 1);
        }
        let (mut head, mut tail) = (self.head.load(Relaxed), self.tail.load(Relaxed));
        let mut sum = self.sum.load(Relaxed);
        while head != tail
            && at.wrapping_sub(self.starts[tail as usize % WINDOW].load(Relaxed)) >= WINDOW_US
        {
            sum -= self.spans[tail as usize % WINDOW].load(Relaxed);
            tail = tail.wrapping_add(1);
        }
        if head.wrapping_sub(tail) == WINDOW as u32 {
            bump(&self.lost, 1);
            sum -= self.spans[tail as usize % WINDOW].load(Relaxed);
            tail = tail.wrapping_add(1);
        }
        self.starts[head as usize % WINDOW].store(at, Relaxed);
        self.spans[head as usize % WINDOW].store(span, Relaxed);
        head = head.wrapping_add(1);
        sum += span;
        if sum > self.occ_max.load(Relaxed) {
            self.occ_max.store(sum, Relaxed);
            self.occ_at_us.store(at, Relaxed);
        }
        self.sum.store(sum, Relaxed);
        self.head.store(head, Relaxed);
        self.tail.store(tail, Relaxed);
    }

    /// Clears the statistics and starts recording. Called by proc0 for either core while that
    /// core's wrapper does not record.
    pub fn start(&self) {
        for word in [
            &self.entries,
            &self.busy,
            &self.max,
            &self.occ_max,
            &self.occ_at_us,
            &self.lost,
            &self.sum,
            &self.head,
            &self.tail,
        ] {
            word.store(0, Relaxed);
        }
        for word in &self.hist {
            word.store(0, Relaxed);
        }
        self.active.store(1, Release);
        rp1_proto::barrier();
    }

    /// Stops recording. A wrapper that already passed its check finishes its record: wait a
    /// moment before the snapshot.
    pub fn stop(&self) {
        self.active.store(0, Release);
        rp1_proto::barrier();
        let start = super::now_us();
        while super::now_us().wrapping_sub(start) < 200 {
            core::hint::spin_loop();
        }
    }

    pub fn snapshot(&self) -> Batch {
        let get = |word: &AtomicU32| word.load(Acquire);
        Batch {
            entries: get(&self.entries),
            busy: get(&self.busy),
            max: get(&self.max),
            occ_max: get(&self.occ_max),
            occ_at_us: get(&self.occ_at_us),
            lost: get(&self.lost),
        }
    }

    /// Each bin with a count, in order.
    pub fn each_bin(&self, mut f: impl FnMut(usize, u32)) {
        for (bin, count) in self.hist.iter().enumerate() {
            let count = count.load(Acquire);
            if count != 0 {
                f(bin, count);
            }
        }
    }
}
