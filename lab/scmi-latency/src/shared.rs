//! The record rings and counters in shared SRAM. Linux reads them through the BAR.
use super::cycles::Edge;
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

/// Header word indices. `analyse.py` has the same list.
pub mod word {
    pub const MAGIC: usize = 0;
    pub const VERSION: usize = 1;
    pub const HEADER_WORDS: usize = 2;
    pub const REQUEST_CAPACITY: usize = 3;
    pub const REQUEST_WORDS: usize = 4;
    pub const ALARM_CAPACITY: usize = 5;
    pub const ALARM_WORDS: usize = 6;
    #[allow(dead_code)]
    pub const STATE: usize = 7;
    pub const MODE: usize = 8;
    pub const PEER: usize = 9;
    pub const BATCH: usize = 10;
    /// tick, lo, hi
    pub const EDGE_BEGIN: usize = 11;
    pub const EDGE_END: usize = 14;
    pub const STAMP_MIN: usize = 17;
    pub const STAMP_MAX: usize = 18;
    pub const ENTRIES57: usize = 19;
    pub const BUSY57: usize = 20;
    pub const REQUESTS: usize = 21;
    pub const ENTRIES53: usize = 22;
    pub const ENTRIES_ALARM: usize = 23;
    pub const ARMS: usize = 24;
    pub const MISSED: usize = 25;
    /// 64-bit timer ticks between the two edges, saturated to one word.
    pub const LENGTH_US: usize = 26;
    pub const COUNT: usize = 32;
}

pub const RUNNING: u32 = 1;
pub const STOPPED: u32 = 2;
pub const DONE: u32 = 3;
const MAGIC: u32 = u32::from_le_bytes(*b"SLAT");
const VERSION: u32 = 3;
const RECORDS: usize = 256;
/// Entries that may still arrive after a push reported the ring full.
const RESERVE: u32 = 4;

/// One writing handler, drained by Linux between batches.
#[repr(C)]
pub struct Ring<const W: usize> {
    head: AtomicU32,
    _reserved: AtomicU32,
    lost: AtomicU32,
    records: [[AtomicU32; W]; RECORDS],
}

impl<const W: usize> Ring<W> {
    const fn new() -> Self {
        Self {
            head: AtomicU32::new(0),
            _reserved: AtomicU32::new(0),
            lost: AtomicU32::new(0),
            records: [const { [const { AtomicU32::new(0) }; W] }; RECORDS],
        }
    }

    /// Returns whether the batch may go on. A full ring counts the record as lost.
    #[inline(always)]
    pub fn push(&self, record: [u32; W]) -> bool {
        let head = self.head.load(Relaxed);
        let used = head.wrapping_sub(super::control(if W == 9 { 1 } else { 2 }).load(Acquire));
        if used >= RECORDS as u32 {
            self.lost.store(self.lost.load(Relaxed) + 1, Relaxed);
            return false;
        }
        let slot = &self.records[head as usize % RECORDS];
        for (word, value) in slot.iter().zip(record) {
            word.store(value, Relaxed);
        }
        self.head.store(head.wrapping_add(1), Release);
        used < RECORDS as u32 - RESERVE
    }

    pub fn lost(&self) -> u32 {
        self.lost.load(Relaxed)
    }
}

#[repr(C)]
pub struct Shared {
    header: [AtomicU32; word::COUNT],
    pub requests: Ring<9>,
    pub alarms: Ring<5>,
}

#[unsafe(link_section = ".shared")]
pub static SHARED: Shared = Shared {
    header: [const { AtomicU32::new(0) }; word::COUNT],
    requests: Ring::new(),
    alarms: Ring::new(),
};

impl Shared {
    pub fn describe(&self) {
        for (index, value) in [
            (word::VERSION, VERSION),
            (word::HEADER_WORDS, word::COUNT as u32),
            (word::REQUEST_CAPACITY, RECORDS as u32),
            (word::REQUEST_WORDS, 9),
            (word::ALARM_CAPACITY, RECORDS as u32),
            (word::ALARM_WORDS, 5),
        ] {
            self.set(index, value);
        }
        self.set_release(word::MAGIC, MAGIC);
    }

    pub fn get(&self, index: usize) -> u32 {
        self.header[index].load(Acquire)
    }

    pub fn set(&self, index: usize, value: u32) {
        self.header[index].store(value, Relaxed);
    }

    pub fn set_release(&self, index: usize, value: u32) {
        self.header[index].store(value, Release);
    }

    pub fn edge(&self, index: usize, edge: Edge) {
        for (offset, value) in [edge.tick, edge.lo, edge.hi].into_iter().enumerate() {
            self.set(index + offset, value);
        }
    }
}
