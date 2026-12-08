//! How long proc0's SCMI server (IRQ57, priority 6) holds off lower-priority code.
//!
//! A sampler in ISRAM reads proc0's SysTick in a tight loop and records every gap longer than
//! [`THRESHOLD`] cycles, with the SCMI header the server has just answered. It runs as proc0's
//! thread (`THREAD`), inside a priority 7 handler (`HANDLER`), or as the thread while a lab
//! wrapper replaces vector 57 at run time and stamps the product's handler (`WRAPPED`). The
//! product's handler is unchanged in every mode. `collect.py` drives the batches from Linux and
//! drains the records, `analyse.py` reports them.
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
}

/// Host command word and the address of [`SHARED`], in the lab words of the link page.
const COMMAND: *mut u32 = (rp1_proto::LINK_START + 0x28) as *mut u32;
const DESCRIPTOR: *mut u32 = (rp1_proto::LINK_START + 0x2c) as *mut u32;
const RUN: u32 = 0x5350_0100;
const STOP: u32 = 0x5350_0200;
const FINISH: u32 = 0x5350_0300;
const MODE_MASK: u32 = 0x0f;

const THREAD: u32 = 0;
const HANDLER: u32 = 1;
const WRAPPED: u32 = 2;

/// A pass longer than this many cycles is a gap. One pass takes a few cycles.
const THRESHOLD: u32 = 64;
/// Passes between two reads of the command word, which is in shared SRAM.
const POLL_PASSES: u32 = 4096;
const CALIBRATIONS: u32 = 256;

const SHMEM: usize = rp1_hal::scmi::SHMEM;
/// SCMI shared memory words: LENGTH, message header, first payload word.
const SHMEM_LENGTH: usize = 5;
const SHMEM_HEADER: usize = 6;
const SHMEM_PAYLOAD: usize = 7;

const SYSTICK_CSR: *mut u32 = 0xe000_e010 as *mut u32;
const SYSTICK_RVR: *mut u32 = 0xe000_e014 as *mut u32;
const SYSTICK_CVR: *mut u32 = 0xe000_e018 as *mut u32;
const MASK: u32 = 0xff_ffff;
const VTOR: *const u32 = 0xe000_ed08 as *const u32;
const IRQ57: usize = 57;

// Proc0's DSRAM. The wrapper writes them, the sampler reads them after a gap.
static WRAP_ENTRIES: AtomicU32 = AtomicU32::new(0);
static WRAP_BODY: AtomicU32 = AtomicU32::new(0);
static WRAP_HEADER: AtomicU32 = AtomicU32::new(0);
static WRAP_ARG: AtomicU32 = AtomicU32::new(0);
static HANDLER_RAN: AtomicBool = AtomicBool::new(false);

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

#[inline(always)]
fn command() -> u32 {
    unsafe { COMMAND.read_volatile() }
}

/// The record ring and header words in shared SRAM. Linux reads them through the BAR.
mod shared {
    use super::*;

    pub mod word {
        pub const MAGIC: usize = 0;
        pub const VERSION: usize = 1;
        pub const HEADER_WORDS: usize = 2;
        pub const CAPACITY: usize = 3;
        pub const RECORD_WORDS: usize = 4;
        pub const STATE: usize = 5;
        pub const MODE: usize = 6;
        pub const BATCH: usize = 7;
        pub const THRESHOLD: usize = 8;
        pub const POLLS: usize = 9;
        pub const PASS_MIN: usize = 10;
        pub const PASS_MAX: usize = 11;
        pub const GAPS: usize = 12;
        pub const REQUESTS_BEFORE: usize = 13;
        pub const REQUESTS_AFTER: usize = 14;
        pub const SPURIOUS_BEFORE: usize = 15;
        pub const SPURIOUS_AFTER: usize = 16;
        pub const DUPLICATES_BEFORE: usize = 17;
        pub const DUPLICATES_AFTER: usize = 18;
        pub const WRAP_ENTRIES: usize = 19;
        pub const STAMP_MIN: usize = 20;
        pub const STAMP_MAX: usize = 21;
        pub const MS_CYCLES: usize = 22;
        pub const LENGTH_US: usize = 23;
        pub const POLL_PASSES: usize = 24;
        pub const COUNT: usize = 32;
    }

    pub const RUNNING: u32 = 1;
    pub const STOPPED: u32 = 2;
    pub const DONE: u32 = 3;
    const MAGIC: u32 = u32::from_le_bytes(*b"SPRE");
    const VERSION: u32 = 1;
    pub const RECORDS: usize = 256;
    /// gap, end cycle, header and status after the gap, wrapper body, wrapper entries since the
    /// previous record, wrapper header, wrapper first argument.
    pub const RECORD_WORDS: usize = 8;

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
        pub ring: Ring,
    }

    #[unsafe(link_section = ".shared")]
    pub static SHARED: Shared = Shared {
        header: [const { AtomicU32::new(0) }; word::COUNT],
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

/// The sampler: SysTick in a tight loop until the host writes STOP. ISRAM, core registers and
/// DSRAM only, except after a gap and at a command poll, which both restart the interval.
#[rp1_rt::isram]
fn sample() {
    let (mut pass_min, mut pass_max, mut polls, mut gaps) = (u32::MAX, 0, 0u32, 0u32);
    let mut wraps = WRAP_ENTRIES.load(Relaxed);
    let mut previous = cycle();
    loop {
        for _ in 0..POLL_PASSES {
            let now = cycle();
            let pass = now.wrapping_sub(previous) & MASK;
            previous = now;
            if pass > THRESHOLD {
                // The server has answered: its header and status stay until Linux's next request.
                let entries = WRAP_ENTRIES.load(Relaxed);
                SHARED.ring.push([
                    pass,
                    now,
                    shmem(SHMEM_HEADER),
                    shmem(SHMEM_PAYLOAD),
                    WRAP_BODY.load(Relaxed),
                    entries.wrapping_sub(wraps),
                    WRAP_HEADER.load(Relaxed),
                    WRAP_ARG.load(Relaxed),
                ]);
                wraps = entries;
                gaps = gaps.wrapping_add(1);
                previous = cycle();
            } else {
                pass_min = pass_min.min(pass);
                pass_max = pass_max.max(pass);
            }
        }
        polls = polls.wrapping_add(1);
        if command() == STOP {
            break;
        }
        previous = cycle();
    }
    SHARED.set(word::PASS_MIN, pass_min);
    SHARED.set(word::PASS_MAX, pass_max);
    SHARED.set(word::POLLS, polls);
    SHARED.set(word::GAPS, gaps);
}

/// Vector 57 in `WRAPPED` mode: the product's handler between two SysTick stamps.
#[rp1_rt::isram]
extern "C" fn wrapped57() {
    let header = shmem(SHMEM_HEADER);
    // LENGTH counts the header and the arguments, four bytes each.
    let arg = if shmem(SHMEM_LENGTH) >= 8 {
        shmem(SHMEM_PAYLOAD)
    } else {
        u32::MAX
    };
    let enter = cycle();
    // The product's handler, called as its vector would be.
    unsafe { __rp1_p0_PROC_MISC() };
    let exit = cycle();
    WRAP_BODY.store(exit.wrapping_sub(enter) & MASK, Relaxed);
    WRAP_HEADER.store(header, Relaxed);
    WRAP_ARG.store(arg, Relaxed);
    WRAP_ENTRIES.store(WRAP_ENTRIES.load(Relaxed).wrapping_add(1), Relaxed);
}

#[rp1_rt::isram]
extern "C" fn empty() {
    unsafe { core::arch::asm!("", options(nomem, nostack, preserves_flags)) };
}

/// The wrapper's stamp pair around an empty function.
#[rp1_rt::isram]
fn calibrate() {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..CALIBRATIONS {
        let cost = rp1_rt::interrupt::__primask_free(|| {
            let enter = cycle();
            unsafe { (empty as unsafe extern "C" fn())() };
            cycle().wrapping_sub(enter) & MASK
        });
        min = min.min(cost);
        max = max.max(cost);
    }
    SHARED.set(word::STAMP_MIN, min);
    SHARED.set(word::STAMP_MAX, max);
}

fn product57() -> usize {
    __rp1_p0_PROC_MISC as *const () as usize
}

fn wrapper57() -> usize {
    wrapped57 as *const () as usize
}

/// Replaces vector 57 after checking that it holds `from`.
fn swap57(from: usize, to: usize) {
    // Only the lab writes the table, with proc0 interrupts briefly masked.
    rp1_rt::interrupt::__primask_free(|| unsafe {
        let vector = (VTOR.read_volatile() as *mut usize).add(16 + IRQ57);
        assert_eq!(vector.read_volatile(), from);
        vector.write_volatile(to);
        core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
    });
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
    let before = scmi();
    SHARED.set(word::REQUESTS_BEFORE, before.requests);
    SHARED.set(word::SPURIOUS_BEFORE, before.spurious57);
    SHARED.set(word::DUPLICATES_BEFORE, before.duplicates);
    WRAP_ENTRIES.store(0, Relaxed);
    if mode == WRAPPED {
        swap57(product57(), wrapper57());
    }
    let start = Timer::new().now().ticks();
    SHARED.set_release(word::STATE, shared::RUNNING);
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
        swap57(wrapper57(), product57());
    }
    let after = scmi();
    SHARED.set(word::REQUESTS_AFTER, after.requests);
    SHARED.set(word::SPURIOUS_AFTER, after.spurious57);
    SHARED.set(word::DUPLICATES_AFTER, after.duplicates);
    SHARED.set(word::WRAP_ENTRIES, WRAP_ENTRIES.load(Relaxed));
    SHARED.set(word::LENGTH_US, u32::try_from(length).unwrap_or(u32::MAX));
    SHARED.set(word::MS_CYCLES, ms_cycles());
    log!(
        "SCMI_PREEMPT_BATCH seq={sequence} mode={mode} gaps={} lost={} requests={} spurious57={} wraps={} pass_min={} pass_max={} ms_cycles={} length_us={length}\n",
        SHARED.get(word::GAPS),
        SHARED.ring.lost(),
        after.requests.wrapping_sub(before.requests),
        after.spurious57.wrapping_sub(before.spurious57),
        WRAP_ENTRIES.load(Relaxed),
        SHARED.get(word::PASS_MIN),
        SHARED.get(word::PASS_MAX),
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
    unsafe {
        COMMAND.write_volatile(0);
        DESCRIPTOR.write_volatile(&raw const SHARED as u32);
    }
    rp1_proto::barrier();
    calibrate();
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
        priority(26),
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
