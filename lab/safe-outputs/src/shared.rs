//! The words the two cores share, and the observer of the loopback pins.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_rt::shared;

/// What the owner does in its loop.
pub const QUIET: u32 = 0;
/// Ask for every offer; drive nothing.
pub const ARM: u32 = 1;
/// Ask for every offer and drive `duty`.
pub const ARM_DRIVE: u32 = 2;

/// proc0 writes `mode`, `duty`, `trip_after_us` and the one-shot `request` (`seq << 8 | op`);
/// proc1 writes `done` (`seq`), `trip_at`, `stall_began` / `stall_ended` and its observer.
pub struct Mailbox {
    pub mode: AtomicU32,
    pub duty: AtomicU32,
    pub request: AtomicU32,
    pub done: AtomicU32,
    /// The owner trips this long after its next `arm_local` (0: no trip).
    pub trip_after_us: AtomicU32,
    /// TIMER µs (low word) just before the owner's last `trip()`.
    pub trip_at: AtomicU32,
    pub stall_began: AtomicU32,
    pub stall_ended: AtomicU32,
    /// proc1's observer (the monitor core stalls; proc1 watches).
    pub observer: Edges,
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
pub static MAILBOX: Mailbox = Mailbox {
    mode: AtomicU32::new(QUIET),
    duty: AtomicU32::new(0),
    request: AtomicU32::new(0),
    done: AtomicU32::new(0),
    trip_after_us: AtomicU32::new(0),
    trip_at: AtomicU32::new(0),
    stall_began: AtomicU32::new(0),
    stall_ended: AtomicU32::new(0),
    observer: Edges::new(),
};

/// One-shot requests to the owner.
pub const OP_TRIP: u32 = 1;
/// PRIMASK set for `duty` µs (the argument rides in `duty`).
pub const OP_STALL: u32 = 2;
/// Measure W: FORCE from the thread, in shared SRAM and in ISRAM.
pub const OP_FORCE_CYCLES: u32 = 3;
pub const OP_PANIC: u32 = 4;
pub const OP_FAULT: u32 = 5;
/// proc1 waits for proc0's end (`stall_began` set), watches EN for 200 ms and logs.
pub const OP_WATCH_MONITOR_END: u32 = 6;

/// proc1's results of `OP_FORCE_CYCLES`: min / max cycles, shared SRAM code then ISRAM code.
pub struct ForceCycles(pub [AtomicU32; 4]);
unsafe impl rp1_proto::SharedSafe for ForceCycles {}
#[shared]
pub static FORCE_CYCLES: ForceCycles = ForceCycles([const { AtomicU32::new(0) }; 4]);

/// The last rise and fall of EN, as one core's thread saw them at the loopback pad, and the
/// samples where the PWM pad was high while EN was high. One writer: the core it belongs to.
pub struct Edges {
    pub en_high: AtomicU32,
    pub rose: AtomicU32,
    pub fell: AtomicU32,
    pub out_with_en: AtomicU32,
    pub samples: AtomicU32,
}
impl Edges {
    pub const fn new() -> Self {
        Self {
            en_high: AtomicU32::new(0),
            rose: AtomicU32::new(0),
            fell: AtomicU32::new(0),
            out_with_en: AtomicU32::new(0),
            samples: AtomicU32::new(0),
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
        self.samples.store(self.samples.load(Relaxed) + 1, Relaxed);
    }
    pub fn clear_counts(&self) {
        self.out_with_en.store(0, Relaxed);
        self.samples.store(0, Relaxed);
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

/// PRIMASK set for `us` µs: the calling core stops.
pub fn stall(us: u32) {
    let began = now_us();
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsid i", options(nostack, preserves_flags));
    }
    while since(began) < us {}
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsie i", options(nostack, preserves_flags));
    }
}
