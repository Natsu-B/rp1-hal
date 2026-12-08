//! How long proc0's SCMI server (IRQ57, priority 6) holds off lower-priority code.
//!
//! A sampler in ISRAM reads proc0's SysTick in a tight loop. The interval between two
//! consecutive reads is a pass; a pass of at least [`THRESHOLD`] cycles is a gap and gets a
//! record. Every interval of a batch, from the first stamp to the last, is classified, so no
//! interrupt can fall between two intervals: the record push and the command poll lie inside the
//! next interval, whose class says so, and each class keeps its own histogram of quiet passes as
//! its baseline. A record holds the product's request count and the IRQ53 count over its
//! interval, so an interval with two IRQ57 entries or with an IRQ53 is visible.
//!
//! The sampler runs as proc0's thread (`THREAD`), inside a priority 7 handler (`HANDLER`), or as
//! the thread while a lab wrapper replaces vector 57 at run time and stamps a call to the
//! product's handler (`WRAPPED`). In the first two modes vector 57 is the product's handler.
//! Vector 53 is wrapped in every mode, only to count its entries. `collect.py` drives the batches
//! from Linux and `analyse.py` reports them.
#![no_std]
#![no_main]

use core::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use lab_support::status_nonce;
use rp1_hal::{log, timer::Timer};
use rp1_rt::{Proc0, Proc1, entry, interrupt, interrupt::Priority};

rp1_rt::bind!();

unsafe extern "C" {
    /// The product's IRQ57 handler (the SCMI server), resident in shared SRAM.
    fn __rp1_p0_PROC_MISC();
    /// The product's IRQ53 handler (PERSTn).
    fn __rp1_p0_PCIE_OUT();
}

/// Host command word and the address of [`SHARED`], in the lab words of the link page.
const COMMAND: *mut u32 = (rp1_proto::LINK_START + 0x28) as *mut u32;
const DESCRIPTOR: *mut u32 = (rp1_proto::LINK_START + 0x2c) as *mut u32;
/// The SCMI server's published state: `Serving` carries the request count in the high half.
const PLAT_SCMI: *const u32 =
    (rp1_proto::LINK_START + rp1_proto::status::PLAT_SCMI as u32) as *const u32;
const RUN: u32 = 0x5350_0100;
const STOP: u32 = 0x5350_0200;
const FINISH: u32 = 0x5350_0300;
const MODE_MASK: u32 = 0x0f;

const THREAD: u32 = 0;
const HANDLER: u32 = 1;
const WRAPPED: u32 = 2;

/// A pass of at least this many cycles is a gap. A quiet pass, also one holding a record push
/// or a poll, is far shorter; the shortest IRQ57 is far longer (HW 2026-12-08: 681 cycles).
const THRESHOLD: u32 = 256;
/// Passes between two reads of the command word, which is in shared SRAM.
const POLL_PASSES: u32 = 4096;
const CALIBRATIONS: u32 = 256;
/// Interval classes: what besides the loop lies between the two stamps of a pass.
const AFTER_RECORD: usize = 1;
const AFTER_POLL: usize = 2;
const CLASSES: usize = 4;
/// Quiet passes are counted in bins of two cycles below the threshold.
const BIN_SHIFT: u32 = 1;
const BINS: usize = (THRESHOLD >> BIN_SHIFT) as usize;

const SHMEM: usize = rp1_hal::scmi::SHMEM;
/// SCMI shared memory words: channel status (bit 0 FREE), LENGTH, message header, payload.
const SHMEM_STATUS: usize = 1;
const SHMEM_LENGTH: usize = 5;
const SHMEM_HEADER: usize = 6;
const SHMEM_PAYLOAD: usize = 7;

const SYSTICK_CSR: *mut u32 = 0xe000_e010 as *mut u32;
const SYSTICK_RVR: *mut u32 = 0xe000_e014 as *mut u32;
const SYSTICK_CVR: *mut u32 = 0xe000_e018 as *mut u32;
const MASK: u32 = 0xff_ffff;
const VTOR: *const u32 = 0xe000_ed08 as *const u32;
const IRQ53: usize = 53;
const IRQ57: usize = 57;
const TIMER_0_IRQ: usize = 26;

// Proc0's DSRAM. The wrappers write them, the sampler reads them after a gap.
static WRAP_ENTRIES: AtomicU32 = AtomicU32::new(0);
static WRAP_SPAN: AtomicU32 = AtomicU32::new(0);
static WRAP_HEADER: AtomicU32 = AtomicU32::new(0);
static WRAP_ARG0: AtomicU32 = AtomicU32::new(0);
static WRAP_ARG1: AtomicU32 = AtomicU32::new(0);
static ENTRIES53: AtomicU32 = AtomicU32::new(0);
static HANDLER_RAN: AtomicBool = AtomicBool::new(false);
/// Quiet-pass histograms of the running batch, one per interval class. Only the sampler
/// writes them; the thread copies them to shared SRAM after the batch.
static mut HISTOGRAM: [[u32; BINS]; CLASSES] = [[0; BINS]; CLASSES];

/// The fixture owns proc0's SysTick: free-running on clk_sys, without its exception.
fn systick_init() {
    unsafe {
        SYSTICK_RVR.write_volatile(MASK);
        SYSTICK_CVR.write_volatile(0);
        SYSTICK_CSR.write_volatile(0b101);
    }
}

/// SysTick as an up-counting 24-bit cycle count.
#[inline(always)]
fn cycle() -> u32 {
    MASK - unsafe { SYSTICK_CVR.read_volatile() }
}

#[inline(always)]
fn shmem(word: usize) -> u32 {
    unsafe { ((SHMEM + 4 * word) as *const u32).read_volatile() }
}

/// The product's request count as IRQ57 last published it (saturates at 0xffff).
#[inline(always)]
fn requests() -> u32 {
    (unsafe { PLAT_SCMI.read_volatile() }) >> 16
}

#[inline(always)]
fn command() -> u32 {
    unsafe { COMMAND.read_volatile() }
}

#[inline(always)]
fn mask() {
    unsafe { core::arch::asm!("cpsid i", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
fn unmask() {
    unsafe { core::arch::asm!("cpsie i", options(nomem, nostack, preserves_flags)) };
}

/// The record ring, histograms and header words in shared SRAM. Linux reads them through the BAR.
mod shared {
    use super::*;

    pub mod word {
        pub const MAGIC: usize = 0;
        pub const VERSION: usize = 1;
        pub const HEADER_WORDS: usize = 2;
        pub const CAPACITY: usize = 3;
        pub const RECORD_WORDS: usize = 4;
        /// RUNNING once the sampler has taken its first stamp.
        pub const STATE: usize = 5;
        pub const MODE: usize = 6;
        pub const BATCH: usize = 7;
        pub const THRESHOLD: usize = 8;
        pub const POLLS: usize = 9;
        pub const NONCE: usize = 10;
        pub const GAPS: usize = 11;
        /// The product's request count at the first and the last stamp, read with interrupts
        /// masked next to the stamp.
        pub const REQUESTS_FIRST: usize = 12;
        pub const REQUESTS_LAST: usize = 13;
        /// `ScmiStats` before and after the batch (a wider window than the stamps).
        pub const REQUESTS_BEFORE: usize = 14;
        pub const REQUESTS_AFTER: usize = 15;
        pub const SPURIOUS_BEFORE: usize = 16;
        pub const SPURIOUS_AFTER: usize = 17;
        pub const DUPLICATES_BEFORE: usize = 18;
        pub const DUPLICATES_AFTER: usize = 19;
        /// Wrapper entries and IRQ53 entries between the first and the last stamp.
        pub const WRAP_ENTRIES: usize = 20;
        pub const ENTRIES53: usize = 21;
        /// The wrapper's stamp pair around a call to an empty function in shared SRAM.
        pub const STAMP_MIN: usize = 22;
        pub const STAMP_MAX: usize = 23;
        pub const MS_CYCLES: usize = 24;
        pub const LENGTH_US: usize = 25;
        pub const POLL_PASSES: usize = 26;
        pub const CLASSES: usize = 27;
        pub const BINS: usize = 28;
        pub const BIN_SHIFT: usize = 29;
        pub const COUNT: usize = 32;
    }

    pub const RUNNING: u32 = 1;
    pub const STOPPED: u32 = 2;
    pub const DONE: u32 = 3;
    const MAGIC: u32 = u32::from_le_bytes(*b"SPRE");
    const VERSION: u32 = 2;
    pub const RECORDS: usize = 256;
    /// gap, end stamp, info (class | stable << 2 | requests << 8 | IRQ53 << 16), header and
    /// response status after the gap, wrapped call span, wrapper entries in the interval,
    /// the wrapper's request header and first two arguments.
    pub const RECORD_WORDS: usize = 10;

    /// One writer (the sampler), drained by Linux between batches. Plain loads and stores only.
    #[repr(C)]
    pub struct Ring {
        head: AtomicU32,
        tail: AtomicU32,
        lost: AtomicU32,
        records: [[AtomicU32; RECORD_WORDS]; RECORDS],
    }

    impl Ring {
        const fn new() -> Self {
            Self {
                head: AtomicU32::new(0),
                tail: AtomicU32::new(0),
                lost: AtomicU32::new(0),
                records: [const { [const { AtomicU32::new(0) }; RECORD_WORDS] }; RECORDS],
            }
        }

        /// A full ring counts the record as lost.
        #[inline(always)]
        pub fn push(&self, record: [u32; RECORD_WORDS]) {
            let head = self.head.load(Relaxed);
            if head.wrapping_sub(self.tail.load(Acquire)) >= RECORDS as u32 {
                self.lost.store(self.lost.load(Relaxed) + 1, Relaxed);
                return;
            }
            let slot = &self.records[head as usize % RECORDS];
            for (word, value) in slot.iter().zip(record) {
                word.store(value, Relaxed);
            }
            self.head.store(head.wrapping_add(1), Release);
        }

        pub fn lost(&self) -> u32 {
            self.lost.load(Relaxed)
        }

        pub fn reset_lost(&self) {
            self.lost.store(0, Relaxed);
        }
    }

    #[repr(C)]
    pub struct Shared {
        header: [AtomicU32; word::COUNT],
        pub histogram: [[AtomicU32; BINS]; CLASSES],
        pub ring: Ring,
    }

    #[unsafe(link_section = ".shared")]
    pub static SHARED: Shared = Shared {
        header: [const { AtomicU32::new(0) }; word::COUNT],
        histogram: [const { [const { AtomicU32::new(0) }; BINS] }; CLASSES],
        ring: Ring::new(),
    };

    impl Shared {
        pub fn describe(&self) {
            for (index, value) in [
                (word::VERSION, VERSION),
                (word::HEADER_WORDS, word::COUNT as u32),
                (word::CAPACITY, RECORDS as u32),
                (word::RECORD_WORDS, RECORD_WORDS as u32),
                (word::THRESHOLD, THRESHOLD),
                (word::POLL_PASSES, POLL_PASSES),
                (word::CLASSES, CLASSES as u32),
                (word::BINS, BINS as u32),
                (word::BIN_SHIFT, BIN_SHIFT),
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
    }
}

use shared::{SHARED, word};

/// The sampler. ISRAM, core registers and DSRAM only, except in a gap's record path and the
/// command poll, which both lie inside the next interval and set its class.
#[rp1_rt::isram]
fn sample() {
    let histogram = (&raw mut HISTOGRAM).cast::<u32>();
    let (mut polls, mut gaps) = (0u32, 0u32);
    let mut wraps = WRAP_ENTRIES.load(Relaxed);
    let mut entries53 = ENTRIES53.load(Relaxed);
    let (wraps_first, entries53_first) = (wraps, entries53);
    mask();
    let mut seen = requests();
    let mut previous = cycle();
    unmask();
    SHARED.set(word::REQUESTS_FIRST, seen);
    // The acknowledgement and the stores above lie in the first interval.
    SHARED.set_release(word::STATE, shared::RUNNING);
    let mut class = AFTER_RECORD;
    let mut stop = false;
    while !stop {
        for _ in 0..POLL_PASSES {
            let now = cycle();
            let pass = now.wrapping_sub(previous) & MASK;
            previous = now;
            if pass < THRESHOLD {
                // A quiet pass of this class: its baseline.
                unsafe {
                    let bin = histogram.add(class * BINS + (pass >> BIN_SHIFT) as usize);
                    bin.write(bin.read() + 1);
                }
                class = 0;
            } else {
                record(pass, now, class, &mut seen, &mut entries53, &mut wraps);
                gaps = gaps.wrapping_add(1);
                class = AFTER_RECORD;
            }
        }
        polls = polls.wrapping_add(1);
        stop = command() == STOP;
        class |= AFTER_POLL;
    }
    // The last interval ends at a stamp taken with interrupts masked, next to the last read of
    // the request count, so no IRQ57 falls outside the intervals.
    mask();
    let now = cycle();
    let pass = now.wrapping_sub(previous) & MASK;
    if pass >= THRESHOLD {
        record(pass, now, class, &mut seen, &mut entries53, &mut wraps);
        gaps = gaps.wrapping_add(1);
    } else {
        seen = requests();
        entries53 = ENTRIES53.load(Relaxed);
        wraps = WRAP_ENTRIES.load(Relaxed);
    }
    unmask();
    SHARED.set(word::REQUESTS_LAST, seen);
    SHARED.set(word::ENTRIES53, entries53.wrapping_sub(entries53_first));
    SHARED.set(word::WRAP_ENTRIES, wraps.wrapping_sub(wraps_first));
    SHARED.set(word::POLLS, polls);
    SHARED.set(word::GAPS, gaps);
}

/// The record of the gap that ended at `now`. The header and response status count only when
/// the channel is FREE before and after and the header reads the same twice (`stable`): Linux
/// clears FREE before it writes the next request.
#[inline(always)]
fn record(pass: u32, now: u32, class: usize, seen: &mut u32, entries53: &mut u32, wraps: &mut u32) {
    let requests = requests();
    let irq53 = ENTRIES53.load(Relaxed);
    let wrapped = WRAP_ENTRIES.load(Relaxed);
    let free = shmem(SHMEM_STATUS);
    let header = shmem(SHMEM_HEADER);
    let status = shmem(SHMEM_PAYLOAD);
    let again = shmem(SHMEM_HEADER);
    let free_again = shmem(SHMEM_STATUS);
    let stable = header == again && free & free_again & 1 != 0;
    let info = class as u32
        | u32::from(stable) << 2
        | requests.wrapping_sub(*seen).min(0xff) << 8
        | irq53.wrapping_sub(*entries53).min(0xff) << 16;
    SHARED.ring.push([
        pass,
        now,
        info,
        header,
        status,
        WRAP_SPAN.load(Relaxed),
        wrapped.wrapping_sub(*wraps),
        WRAP_HEADER.load(Relaxed),
        WRAP_ARG0.load(Relaxed),
        WRAP_ARG1.load(Relaxed),
    ]);
    *seen = requests;
    *entries53 = irq53;
    *wraps = wrapped;
}

/// Vector 57 in `WRAPPED` mode: the request as it arrived, then a call to the product's handler
/// between two SysTick stamps. The call reaches shared SRAM through the same linker veneer form
/// as [`calibrate`]'s call to [`empty_sram`].
#[rp1_rt::isram]
extern "C" fn wrapped57() {
    let header = shmem(SHMEM_HEADER);
    // LENGTH counts the header and the arguments, four bytes each.
    let length = shmem(SHMEM_LENGTH);
    let arg = |i: u32| {
        if length >= 4 * (i + 2) {
            shmem(SHMEM_PAYLOAD + i as usize)
        } else {
            u32::MAX
        }
    };
    let (arg0, arg1) = (arg(0), arg(1));
    let enter = cycle();
    // The product's handler, called as its vector would be.
    unsafe { __rp1_p0_PROC_MISC() };
    let exit = cycle();
    WRAP_SPAN.store(exit.wrapping_sub(enter) & MASK, Relaxed);
    WRAP_HEADER.store(header, Relaxed);
    WRAP_ARG0.store(arg0, Relaxed);
    WRAP_ARG1.store(arg1, Relaxed);
    WRAP_ENTRIES.store(WRAP_ENTRIES.load(Relaxed).wrapping_add(1), Relaxed);
}

/// Vector 53 in every mode: counts the entry and runs the product's handler.
#[rp1_rt::isram]
extern "C" fn counted53() {
    ENTRIES53.store(ENTRIES53.load(Relaxed).wrapping_add(1), Relaxed);
    unsafe { __rp1_p0_PCIE_OUT() };
}

/// The calibration callee: in shared SRAM like the product's handler.
#[rp1_rt::cold]
extern "C" fn empty_sram() {
    unsafe { core::arch::asm!("", options(nomem, nostack, preserves_flags)) };
}

/// The wrapper's stamp pair around a call to [`empty_sram`].
#[rp1_rt::isram]
fn calibrate() {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..CALIBRATIONS {
        let cost = rp1_rt::interrupt::__primask_free(|| {
            let enter = cycle();
            empty_sram();
            cycle().wrapping_sub(enter) & MASK
        });
        min = min.min(cost);
        max = max.max(cost);
    }
    SHARED.set(word::STAMP_MIN, min);
    SHARED.set(word::STAMP_MAX, max);
}

fn vector(irq: usize) -> *mut usize {
    unsafe { (VTOR.read_volatile() as *mut usize).add(16 + irq) }
}

/// Replaces vector `irq` after checking that it holds `from`.
fn swap(irq: usize, from: usize, to: usize) {
    // Only the lab writes the table, with proc0 interrupts briefly masked.
    rp1_rt::interrupt::__primask_free(|| unsafe {
        let vector = vector(irq);
        assert_eq!(vector.read_volatile(), from);
        vector.write_volatile(to);
        core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
    });
}

fn address(f: unsafe extern "C" fn()) -> usize {
    f as *const () as usize
}

/// SysTick cycles in 1000 µs of the 1 MHz timer, with interrupts masked.
fn ms_cycles() -> u32 {
    let timer = Timer::new();
    rp1_rt::interrupt::__primask_free(|| {
        let edge = || {
            let start = timer.now_32().ticks();
            while timer.now_32().ticks() == start {}
            (cycle(), timer.now_32().ticks())
        };
        let (begin, tick) = edge();
        while timer.now_32().ticks().wrapping_sub(tick) < 999 {}
        let (end, _) = edge();
        end.wrapping_sub(begin) & MASK
    })
}

#[interrupt(proc0)]
fn TIMER_0() {
    HANDLER_RAN.store(true, Relaxed);
    sample();
}

fn batch(
    sequence: u32,
    mode: u32,
    scmi: &impl Fn() -> rp1_hal::scmi::ScmiStats,
    line: &mut impl FnMut(),
) {
    SHARED.set(word::MODE, mode);
    SHARED.set(word::BATCH, sequence);
    SHARED.ring.reset_lost();
    // In place: a zero array as a value would take its size on the stack.
    let histogram = (&raw mut HISTOGRAM).cast::<u32>();
    for i in 0..CLASSES * BINS {
        unsafe { histogram.add(i).write_volatile(0) };
    }
    let before = scmi();
    SHARED.set(word::REQUESTS_BEFORE, before.requests);
    SHARED.set(word::SPURIOUS_BEFORE, before.spurious57);
    SHARED.set(word::DUPLICATES_BEFORE, before.duplicates);
    if mode == WRAPPED {
        swap(IRQ57, address(__rp1_p0_PROC_MISC), address(wrapped57));
    }
    let start = Timer::new().now().ticks();
    if mode == HANDLER {
        HANDLER_RAN.store(false, Relaxed);
        // Proc0's thread runs below every priority, so the handler takes the batch.
        line();
        // The barriers make the pend take effect before the check.
        unsafe { core::arch::asm!("dsb", "isb", options(nostack, preserves_flags)) };
        assert!(
            HANDLER_RAN.load(Relaxed),
            "the priority 7 handler did not run"
        );
    } else {
        sample();
    }
    let length = Timer::new().now().ticks() - start;
    if mode == WRAPPED {
        swap(IRQ57, address(wrapped57), address(__rp1_p0_PROC_MISC));
    }
    let after = scmi();
    SHARED.set(word::REQUESTS_AFTER, after.requests);
    SHARED.set(word::SPURIOUS_AFTER, after.spurious57);
    SHARED.set(word::DUPLICATES_AFTER, after.duplicates);
    SHARED.set(word::LENGTH_US, u32::try_from(length).unwrap_or(u32::MAX));
    let histogram = (&raw const HISTOGRAM).cast::<u32>();
    for (i, word) in SHARED.histogram.iter().flatten().enumerate() {
        word.store(unsafe { histogram.add(i).read_volatile() }, Relaxed);
    }
    SHARED.set(word::MS_CYCLES, ms_cycles());
    log!(
        "SCMI_PREEMPT_BATCH nonce={:08x} seq={sequence} mode={mode} gaps={} lost={} requests={} spurious57={} duplicates={} irq53={} wraps={} ms_cycles={} length_us={length}\n",
        SHARED.get(word::NONCE),
        SHARED.get(word::GAPS),
        SHARED.ring.lost(),
        SHARED
            .get(word::REQUESTS_LAST)
            .wrapping_sub(SHARED.get(word::REQUESTS_FIRST)),
        after.spurious57.wrapping_sub(before.spurious57),
        after.duplicates.wrapping_sub(before.duplicates),
        SHARED.get(word::ENTRIES53),
        SHARED.get(word::WRAP_ENTRIES),
        SHARED.get(word::MS_CYCLES),
    )
    .unwrap();
    unsafe { COMMAND.write_volatile(0) };
    SHARED.set_release(word::STATE, shared::STOPPED);
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap_or_else(|_| {
            let _ = log!("PLAT_INIT ok=0\n");
            panic!("platform init failed")
        });
    systick_init();
    SHARED.describe();
    let nonce = status_nonce::publish(&sys.report);
    SHARED.set(word::NONCE, nonce);
    unsafe {
        COMMAND.write_volatile(0);
        DESCRIPTOR.write_volatile(&raw const SHARED as u32);
    }
    rp1_proto::barrier();
    calibrate();
    swap(IRQ53, address(__rp1_p0_PCIE_OUT), address(counted53));
    let mut line = p.irq.TIMER_0;
    line.set_priority(Priority::new(7).unwrap());
    line.enable();
    p.proc1.launch(&mut core).unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let priority = |irq: usize| unsafe { (0xe000_e400 as *const u8).add(irq).read_volatile() } >> 5;
    log!(
        "SCMI_PREEMPT_READY nonce={nonce:08x} threshold={THRESHOLD} stamp_min={} stamp_max={} irq57_priority={} handler_priority={}\n",
        SHARED.get(word::STAMP_MIN),
        SHARED.get(word::STAMP_MAX),
        priority(IRQ57),
        priority(TIMER_0_IRQ),
    )
    .unwrap();
    let stats = || sys.scmi.stats();
    let mut pend = || line.pend();
    // The first batch covers Linux's clock discovery and runs until the collector stops it.
    let mut sequence = 0;
    batch(sequence, THREAD, &stats, &mut pend);
    loop {
        match command() {
            FINISH => break,
            run if run & !MODE_MASK == RUN && run & MODE_MASK <= WRAPPED => {
                sequence += 1;
                unsafe { COMMAND.write_volatile(0) };
                batch(sequence, run & MODE_MASK, &stats, &mut pend);
            }
            _ => core::hint::spin_loop(),
        }
    }
    log!(
        "SCMI_PREEMPT_END nonce={nonce:08x} batches={}\n",
        sequence + 1
    )
    .unwrap();
    SHARED.set_release(word::STATE, shared::DONE);
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
