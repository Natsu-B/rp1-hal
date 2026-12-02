//! One active IRQ57 window, driven by a traced clk_summary read from Linux.
use crate::rp1;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const IDLE: u32 = 0;
const ARMED: u32 = 1;
const NO_EVENT: u32 = 2;
const SAW_EVENT: u32 = 3;
const REENTERED: u32 = 4;
const WRONG_ENTRY: u32 = 5;

static PHASE: AtomicU32 = AtomicU32::new(IDLE);
static HEADER: AtomicU32 = AtomicU32::new(0);
static ENTRIES: AtomicU32 = AtomicU32::new(0);
static ACTIVE: AtomicU32 = AtomicU32::new(0);
static OPENED: AtomicU32 = AtomicU32::new(0);

const IABR1: *const u32 = 0xe000_e304 as *const u32;
const ISPR1: *const u32 = 0xe000_e204 as *const u32;
const IRQ57: u32 = 1 << (57 - 32);
const HOLD_US: u32 = 5_000;

fn header() -> u32 {
    const HEADER_WORD: *const u32 = (super::SHMEM + 6 * 4) as *const u32;
    unsafe { HEADER_WORD.read_volatile() }
}

pub fn arm() {
    rp1_rt::interrupt::__primask_free(|| {
        HEADER.store(0, Relaxed);
        ENTRIES.store(0, Relaxed);
        ACTIVE.store(0, Relaxed);
        OPENED.store(0, Relaxed);
        PHASE.store(ARMED, Relaxed);
    });
}

pub fn enter(busy: bool) {
    let phase = PHASE.load(Relaxed);
    if !matches!(phase, SAW_EVENT | REENTERED) {
        return;
    }
    if busy && header() == HEADER.load(Relaxed) {
        ENTRIES.store(ENTRIES.load(Relaxed) + 1, Relaxed);
        PHASE.store(REENTERED, Relaxed);
    } else if phase == SAW_EVENT {
        PHASE.store(WRONG_ENTRY, Relaxed);
    }
}

pub fn after_relay(busy: bool) {
    if !busy || PHASE.load(Relaxed) != ARMED {
        return;
    }
    PHASE.store(NO_EVENT, Relaxed);
    // Only this IRQ clears the channel bit. A zero after the product returns also
    // places the observation after its final zero read, with no software pend.
    if unsafe { super::PROC_EVENTS.read_volatile() } & 1 != 0
        || unsafe { IABR1.read_volatile() } & IRQ57 == 0
        || unsafe { ISPR1.read_volatile() } & IRQ57 != 0
    {
        return;
    }
    OPENED.store(1, Relaxed);
    let start = super::now_us();
    while super::now_us().wrapping_sub(start) < HOLD_US {
        if unsafe { super::PROC_EVENTS.read_volatile() } & 1 != 0 {
            HEADER.store(header(), Relaxed);
            ACTIVE.store(
                u32::from(unsafe { IABR1.read_volatile() } & IRQ57 != 0),
                Relaxed,
            );
            PHASE.store(SAW_EVENT, Relaxed);
            break;
        }
    }
}

pub fn report() {
    let (phase, opened, active, header, entries) = rp1_rt::interrupt::__primask_free(|| {
        let phase = PHASE.load(Relaxed);
        PHASE.store(IDLE, Relaxed);
        (
            phase,
            OPENED.load(Relaxed),
            ACTIVE.load(Relaxed),
            HEADER.load(Relaxed),
            ENTRIES.load(Relaxed),
        )
    });
    rp1_hal::log!(
        "RLY_IRQ57_WINDOW opened={opened} active={active} event={} first_match={} header=0x{header:08x} reentries={entries}\n",
        u8::from(matches!(phase, SAW_EVENT | REENTERED | WRONG_ENTRY)),
        u8::from(phase == REENTERED),
    )
    .unwrap();
}
