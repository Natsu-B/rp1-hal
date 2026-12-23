//! One record per tick of the monitor, through rp1-hal's `test-hooks` seam
//! (`rp1_hal::safety::probe`). The generated SysTick handler calls [`monitor_tick`] instead of
//! rp1-hal's (build.rs).
//!
//! Times inside a tick are cycles of proc0's SysTick since the tick was due: the counter reloads
//! at the due time and counts down. The ring stops at the tick that ends a released arm, until
//! [`release`].
use crate::shared::count;
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::safety::{
    State, Table,
    probe::{self, Probe},
};
use rp1_proto::safety::lease::Word;

const SYST_RVR: usize = 0xe000_e014;
const SYST_CVR: usize = 0xe000_e018;
const TIMER_RAWL: usize = 0x400a_c028;

pub const RECORDS: usize = 64;
/// TIMER µs at entry; cycles since due at entry, after the load of `LEASE`, after the first
/// store of a SAFE word to EN and after the last store to a pin register (0: none); the word
/// loaded; the state published at the end.
pub const FIELDS: usize = 7;

struct Ticks {
    records: [[AtomicU32; FIELDS]; RECORDS],
    /// Ticks recorded since the start.
    head: AtomicU32,
    /// The arm whose end stopped the ring, or 0.
    held: AtomicU32,
    /// Ends of released arms while the ring was stopped.
    missed: AtomicU32,
    /// The state published by the last tick.
    state: AtomicU32,
}

// The monitor's handler writes it: resident like the handler (C-1), in proc0's DSRAM.
#[rp1_rt::resident]
static TICKS: Ticks = Ticks {
    records: [const { [const { AtomicU32::new(0) }; FIELDS] }; RECORDS],
    head: AtomicU32::new(0),
    held: AtomicU32::new(0),
    missed: AtomicU32::new(0),
    state: AtomicU32::new(0),
};

#[inline(always)]
fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

/// Cycles since this core's SysTick was last due.
#[inline(always)]
fn since_due() -> u32 {
    read(SYST_RVR).wrapping_sub(read(SYST_CVR)) & 0x00ff_ffff
}

/// The monitor's SysTick with its record.
///
/// # Safety
/// As `rp1_hal::safety::__monitor_tick`, from the generated handler.
#[inline(always)]
pub unsafe fn monitor_tick<const LEASE_US: u32>(table: &'static Table) {
    let entry = since_due();
    let at = read(TIMER_RAWL);
    let enable = probe::enable(table);
    let mut tick = Tick {
        enable: (enable.ctrl(), enable.safe_ctrl()),
        lease: 0,
        word: 0,
        forced: 0,
        stored: 0,
    };
    unsafe { probe::monitor_tick::<LEASE_US>(table, &mut tick) };
    record(entry, at, &tick);
}

struct Tick {
    enable: (u32, u32),
    lease: u32,
    word: u32,
    forced: u32,
    stored: u32,
}

impl Probe for Tick {
    #[inline(always)]
    fn accessed(&mut self) {}
    #[inline(always)]
    fn stored(&mut self, addr: u32, value: u32) {
        self.stored = since_due();
        if self.forced == 0 && (addr, value) == self.enable {
            self.forced = self.stored;
        }
    }
    #[inline(always)]
    fn masked(&mut self) {}
    #[inline(always)]
    fn unmasking(&mut self) {}
    #[inline(always)]
    fn lease(&mut self, word: u32) {
        self.lease = since_due();
        self.word = word;
    }
}

#[rp1_rt::resident(isram)]
fn record(entry: u32, at: u32, tick: &Tick) {
    let armed = State::Armed as u32;
    let before = TICKS.state.load(Relaxed);
    let state = crate::shared::link_read(Word::SafeState.offset());
    TICKS.state.store(state, Relaxed);
    let ended = before & 0xf == armed && state != before;
    if TICKS.held.load(Relaxed) != 0 {
        if ended {
            count(&TICKS.missed);
        }
        return;
    }
    let head = TICKS.head.load(Relaxed);
    let row = &TICKS.records[head as usize % RECORDS];
    row[0].store(at, Relaxed);
    row[1].store(entry, Relaxed);
    row[2].store(tick.lease, Relaxed);
    row[3].store(tick.forced, Relaxed);
    row[4].store(tick.stored, Relaxed);
    row[5].store(tick.word, Relaxed);
    row[6].store(state, Relaxed);
    TICKS.head.store(head.wrapping_add(1), Relaxed);
    if ended {
        TICKS.held.store(before >> 4, Release);
    }
}

/// The arm whose end stopped the ring. From proc0's thread, like the rest below.
pub fn held() -> Option<u32> {
    match TICKS.held.load(Acquire) {
        0 => None,
        arm => Some(arm),
    }
}

/// `(arms that ended unrecorded, records kept)`.
pub fn kept() -> (u32, u32) {
    (
        TICKS.missed.load(Relaxed),
        TICKS.head.load(Relaxed).min(RECORDS as u32),
    )
}

/// Record `index` of those kept, the oldest first.
pub fn row(index: u32) -> [u32; FIELDS] {
    let head = TICKS.head.load(Relaxed);
    let first = head - head.min(RECORDS as u32);
    let row = &TICKS.records[(first + index) as usize % RECORDS];
    core::array::from_fn(|i| row[i].load(Relaxed))
}

/// Record again.
pub fn release() {
    TICKS.held.store(0, Release);
}
