//! proc1 serves SCMI and proc0's IRQ57 relays each request to it (the declaration's
//! `services.scmi = { core = "proc1" }`). The fixture brackets both handlers with their own core's SysTick and
//! keeps, per batch, the relay's spans, each core's busiest 1 ms and the request counts of both
//! sides. Linux drives it through the link page's lab command word; proc0 prints the results
//! on UART0 (`RLY_*` lines, read by `verify.py`).
//!
//! The wrappers replace the two vectors at run time, so the measured handlers are the product's.
//! Failure rows: proc1 holds its server line for a number of ms with `Scmi::deferred` (beyond
//! the budget, on purpose), or stops its thread; proc0 repeatedly sets the relay's force to
//! observe quarantine under a repeated force.
#![no_std]
#![no_main]

mod cycles;
mod irq57_window;
mod stats;

// Included rather than linked from lab-support: the crate boundary changes the image.
#[path = "../../support/src/status_nonce.rs"]
mod status_nonce;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{log, scmi};
use rp1_rt::{Proc0, Proc1, entry};
use stats::{Batch, Stats};

rp1_rt::bind!();

/// Host command word, in the lab words of the link page (Linux: BAR + 0xfec8).
const COMMAND: *mut u32 = (rp1_proto::LINK_START + rp1_proto::lab::slot(0x28) as u32) as *mut u32;
const RUN: u32 = 0x5242_0100;
const STOP: u32 = 0x5242_0200;
const HOLD: u32 = 0x5242_0300;
const HALT1: u32 = 0x5242_0400;
const COUNTS: u32 = 0x5242_0500;
const STUCK: u32 = 0x5242_0600;
const ARM_IRQ57_WINDOW: u32 = 0x5242_0700;
const REPORT_IRQ57_WINDOW: u32 = 0x5242_0800;
const KIND: u32 = 0xffff_ff00;
const ARGUMENT: u32 = 0xff;

const SHMEM: usize = scmi::SHMEM;
const PROC_EVENTS: *const u32 = 0x4000_8008 as *const u32;
/// IO_BANK1 PROC1_INTF: the relay's force, and its SET alias.
const FORCE: *const u32 = 0x400d_4114 as *const u32;
const FORCE_SET: *mut u32 = 0x400d_6114 as *mut u32;
/// How long `STUCK` repeatedly sets the force.
const STUCK_US: u32 = 5_000;
const CALIBRATIONS: u32 = 256;

/// What proc1's thread does: proc0 writes `want` (kind | argument | sequence << 16), proc1
/// answers with the sequence in `done`.
mod peer {
    pub const WFE: u32 = 0;
    pub const SRAM: u32 = 1;
    pub const HOLD: u32 = 2;
    pub const HALT: u32 = 3;
}

#[unsafe(link_section = ".shared")]
static P1_WANT: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static P1_DONE: AtomicU32 = AtomicU32::new(u32::MAX);
/// proc1's start result: 1 serving, 2 refused. proc1 writes it once.
#[unsafe(link_section = ".shared")]
static P1_STARTED: AtomicU32 = AtomicU32::new(0);
/// The span bracket around an empty function on proc1: min, max.
#[unsafe(link_section = ".shared")]
static P1_STAMP: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// proc1's server counters, copied by proc1 when proc0 asks (`want` kind COPY).
#[unsafe(link_section = ".shared")]
static P1_COUNTS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// proc0 brackets the repeated force. proc1 alone updates the sample in its IRQ wrapper.
#[unsafe(link_section = ".shared")]
static STUCK_ACTIVE: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static STUCK_ENTRIES: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static STUCK_IRQ1_ENABLED: AtomicU32 = AtomicU32::new(0);

/// Each core's batch statistics; the wrapper of that core writes them, proc0 reads them between
/// batches.
#[unsafe(link_section = ".shared")]
static STATS: [Stats; 2] = [Stats::new(stats::BIN[0]), Stats::new(stats::BIN[1])];

// The product's handlers by their own names: the generated linker script binds the vectors
// `__rp1_p0_PROC_MISC` and `__rp1_p1_IO_BANK1` to them. Inside the LTO module the name
// `__rp1_p0_PROC_MISC` is rp1-hal's proc0 server, which this image does not link.
unsafe extern "C" {
    fn __rp1_scmi_relay();
    fn __rp1_scmi_proc1_server();
}

#[inline(always)]
fn now_us() -> u32 {
    unsafe { (0x400a_c028 as *const u32).read_volatile() }
}

/// proc0's IRQ57: the relay, bracketed.
#[rp1_rt::isram]
#[unsafe(export_name = "__scmi_relay_measure_irq57")]
extern "C" fn relay() {
    let shmem = |index: usize| unsafe { ((SHMEM + 4 * index) as *const u32).read_volatile() };
    // A request is waiting: the mailbox bit set and the channel not FREE.
    let busy = unsafe { PROC_EVENTS.read_volatile() } & 1 != 0 && shmem(1) & 1 == 0;
    irq57_window::enter(busy);
    let at = now_us();
    let enter = cycles::cycle();
    unsafe { __rp1_scmi_relay() };
    let exit = cycles::cycle();
    STATS[0].record(busy, at, exit.wrapping_sub(enter) & cycles::MASK);
    irq57_window::after_relay(busy);
}

/// proc1's IO_BANK1 line: the server, bracketed.
#[rp1_rt::isram]
#[unsafe(export_name = "__scmi_relay_measure_irq1")]
extern "C" fn server() {
    let busy = unsafe { FORCE.read_volatile() } & 1 != 0;
    let at = now_us();
    let enter = cycles::cycle();
    unsafe { __rp1_scmi_proc1_server() };
    let exit = cycles::cycle();
    STATS[1].record(busy, at, exit.wrapping_sub(enter) & cycles::MASK);
    if STUCK_ACTIVE.load(Acquire) == 1 {
        let enabled = unsafe { (0xe000_e100 as *const u32).read_volatile() } >> 1 & 1;
        STUCK_IRQ1_ENABLED.store(enabled, Relaxed);
        STUCK_ENTRIES.store(STUCK_ENTRIES.load(Relaxed) + 1, Release);
    }
}

#[rp1_rt::isram]
extern "C" fn empty() {
    unsafe { core::arch::asm!("", options(nomem, nostack, preserves_flags)) };
}

/// The bracket's own cost on this core: (min, max) over a few hundred empty spans.
#[rp1_rt::isram]
fn calibrate() -> (u32, u32) {
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..CALIBRATIONS {
        let (enter, exit) = rp1_rt::interrupt::__primask_free(|| {
            let enter = cycles::cycle();
            empty();
            (enter, cycles::cycle())
        });
        let cost = exit.wrapping_sub(enter) & cycles::MASK;
        min = min.min(cost);
        max = max.max(cost);
    }
    (min, max)
}

/// Replaces this core's vector of `irq`, which must hold `original`. Only the lab writes the
/// table, with this core's interrupts briefly masked.
fn install(irq: usize, original: unsafe extern "C" fn(), wrapper: extern "C" fn()) {
    rp1_rt::interrupt::__primask_free(|| unsafe {
        let vectors = (0xe000_ed08 as *const u32).read_volatile() as *mut usize;
        let vector = vectors.add(16 + irq);
        assert_eq!(vector.read_volatile(), original as usize);
        vector.write_volatile(wrapper as usize);
        core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
    });
}

fn command() -> u32 {
    unsafe { COMMAND.read_volatile() }
}

/// Asks proc1's thread for `kind` with `argument` and waits for its answer, at most
/// `limit_us`. Returns false if proc1 did not answer.
fn ask(sequence: &mut u32, kind: u32, argument: u32, limit_us: u32) -> bool {
    *sequence = sequence.wrapping_add(1) & 0xffff;
    P1_WANT.store(kind | argument << 8 | *sequence << 16, Release);
    rp1_rt::send_event();
    let start = now_us();
    while P1_DONE.load(Acquire) != *sequence {
        if now_us().wrapping_sub(start) > limit_us {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

fn requests() -> u32 {
    match scmi::scmi_state() {
        scmi::ScmiState::Serving { requests } => requests.into(),
        _ => u32::MAX,
    }
}

fn state_name() -> &'static str {
    match scmi::scmi_state() {
        scmi::ScmiState::NotStarted => "NotStarted",
        scmi::ScmiState::Serving { .. } => "Serving",
        scmi::ScmiState::Quarantined => "Quarantined",
        _ => "Unknown",
    }
}

/// Both cores' statistics of the batch just ended, and the counters at its end.
fn report(sys: &rp1_hal::platform::System<Proc1>, batch: u32, peer: u32, sequence: &mut u32) {
    for (core, stats) in STATS.iter().enumerate() {
        let b: Batch = stats.snapshot();
        log!(
            "RLY_BATCH n={batch} peer={} core={core} entries={} busy={} max={} occ_max={} occ_at_us={} lost={}\n",
            ["wfe", "sram"][peer as usize],
            b.entries,
            b.busy,
            b.max,
            b.occ_max,
            b.occ_at_us,
            b.lost,
        )
        .unwrap();
        log!(
            "RLY_HIST n={batch} core={core} bin={} counts=",
            stats::BIN[core]
        )
        .unwrap();
        stats.each_bin(|bin, count| {
            let _ = log!("{bin}:{count},");
        });
        log!("\n").unwrap();
    }
    counts(sys, sequence, Mark::Batch(batch));
}

/// What `counts` follows: the end of a batch, a `COUNTS` command, or the stuck force.
#[derive(Clone, Copy)]
enum Mark {
    Batch(u32),
    Command,
    Stuck,
}

/// The counters of both sides: proc0's relays, proc1's server counters, the published state
/// word and proc1's unhandled IRQs, marked with what they follow.
fn counts(sys: &rp1_hal::platform::System<Proc1>, sequence: &mut u32, after: Mark) {
    let copied = ask(sequence, peer_kind::COPY, 0, 10_000);
    let get = |i: usize| P1_COUNTS[i].load(Acquire);
    match after {
        Mark::Batch(n) => log!("RLY_COUNTS after={n}").unwrap(),
        Mark::Command => log!("RLY_COUNTS after=-").unwrap(),
        Mark::Stuck => log!("RLY_COUNTS after=stuck").unwrap(),
    }
    log!(
        " relays={} relay_state={:?} p1_copied={} p1_requests={} p1_duplicates={} p1_spurious={} plat_scmi={}({}) p1_unhandled={}\n",
        sys.scmi.relays(),
        sys.scmi.state(),
        u8::from(copied),
        get(0),
        get(1),
        get(2),
        state_name(),
        requests(),
        P1_UNHANDLED.load(Acquire),
    )
    .unwrap();
}

mod peer_kind {
    pub const COPY: u32 = 4;
}

/// proc1's unhandled IRQ count, copied with the counters.
#[unsafe(link_section = ".shared")]
static P1_UNHANDLED: AtomicU32 = AtomicU32::new(0);

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let prepared = rp1::platform::prepare(&mut core, p.platform).unwrap_or_else(|_| {
        let _ = log!("PLAT_INIT ok=0 step=prepare\n");
        panic!("platform prepare failed")
    });
    cycles::init();
    let launched = p.proc1.launch(&mut core).unwrap();
    let sys = match prepared.start(launched, &mut p.wait_timer) {
        Ok(sys) => sys,
        Err(error) => {
            let _ = log!("PLAT_INIT ok=0 error={error:?}\n");
            panic!("platform start failed")
        }
    };
    // Batch 0 starts here: it covers Linux's clock discovery.
    install(57, __rp1_scmi_relay, relay);
    STATS[0].start();
    let nonce = status_nonce::publish(&sys.report);
    unsafe { COMMAND.write_volatile(0) };
    rp1_proto::barrier();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let (min, max) = calibrate();
    while P1_STARTED.load(Acquire) == 0 {
        core::hint::spin_loop();
    }
    log!(
        "RLY_READY nonce={nonce:08x} p1_start={} stamp0_min={min} stamp0_max={max} stamp1_min={} stamp1_max={}\n",
        P1_STARTED.load(Acquire),
        P1_STAMP[0].load(Acquire),
        P1_STAMP[1].load(Acquire),
    )
    .unwrap();
    let mut sequence = 0;
    let (mut batch, mut peer, mut running) = (0, peer::WFE, true);
    loop {
        let word = command();
        if word == 0 {
            core::hint::spin_loop();
            continue;
        }
        if running {
            STATS[0].stop();
            STATS[1].stop();
            report(&sys, batch, peer, &mut sequence);
            running = false;
        }
        let ok = match word & KIND {
            RUN if word & ARGUMENT <= peer::SRAM => {
                peer = word & ARGUMENT;
                batch += 1;
                let ok = ask(&mut sequence, peer, 0, 10_000);
                STATS[0].start();
                STATS[1].start();
                running = true;
                ok
            }
            STOP => true,
            HOLD if (1..=200).contains(&(word & ARGUMENT)) => {
                let ms = word & ARGUMENT;
                let (before, at) = (requests(), now_us());
                let ok = ask(&mut sequence, peer::HOLD, ms, ms * 1_000 + 10_000);
                log!(
                    "RLY_HOLD ms={ms} held_us={} requests_before={before} requests_after={} relays={}\n",
                    now_us().wrapping_sub(at),
                    requests(),
                    sys.scmi.relays(),
                )
                .unwrap();
                ok
            }
            HALT1 => {
                // proc1 records its stop and parks in WFE with interrupts open: its server
                // keeps serving. It does not answer.
                let _ = ask(&mut sequence, peer::HALT, 0, 1_000);
                true
            }
            COUNTS => {
                counts(&sys, &mut sequence, Mark::Command);
                true
            }
            ARM_IRQ57_WINDOW => {
                irq57_window::arm();
                true
            }
            REPORT_IRQ57_WINDOW => {
                irq57_window::report();
                true
            }
            STUCK => {
                // Reassert the force so proc1 can reach its quarantine streak.
                let before = STUCK_ENTRIES.load(Acquire);
                STUCK_ACTIVE.store(1, Release);
                let at = now_us();
                while now_us().wrapping_sub(at) < STUCK_US {
                    unsafe { FORCE_SET.write_volatile(1) };
                    let _ = unsafe { FORCE.read_volatile() };
                }
                STUCK_ACTIVE.store(0, Release);
                counts(&sys, &mut sequence, Mark::Stuck);
                let entries = STUCK_ENTRIES.load(Acquire).wrapping_sub(before);
                log!(
                    "RLY_STUCK entries_delta={entries} irq1_enabled={}\n",
                    match (entries, STUCK_IRQ1_ENABLED.load(Relaxed)) {
                        (0, _) => "-",
                        (_, 0) => "0",
                        _ => "1",
                    },
                )
                .unwrap();
                true
            }
            _ => false,
        };
        log!("RLY_DONE cmd=0x{word:08x} ok={}\n", u8::from(ok)).unwrap();
        unsafe { COMMAND.write_volatile(0) };
    }
}

/// 32-bit instructions in a row from shared SRAM, as lab/scmi-latency's peer.
#[rp1_rt::cold]
fn busy_sram() {
    for _ in 0..64 {
        unsafe {
            core::arch::asm!(
                ".rept 256",
                "nop.w",
                ".endr",
                options(nomem, nostack, preserves_flags)
            )
        };
    }
}

/// Holds the server's line for `ms`: requests wait in the relay's force (rows F2, F3).
fn hold(scmi: &scmi::Scmi<Proc1>, ms: u32) {
    let _ = scmi.deferred(|| {
        let start = now_us();
        while now_us().wrapping_sub(start) < ms * 1_000 {
            core::hint::spin_loop();
        }
    });
}

#[entry(proc1)]
fn main1(_core: Proc1, p: rp1::Proc1Resources) -> ! {
    // Started by the generated code before this `main`.
    let scmi = match p.scmi {
        Ok(scmi) => scmi,
        Err(_) => {
            P1_STARTED.store(2, Release);
            loop {
                rp1_rt::wait_for_event();
            }
        }
    };
    cycles::init();
    install(1, __rp1_scmi_proc1_server, server);
    let (min, max) = calibrate();
    P1_STAMP[0].store(min, Relaxed);
    P1_STAMP[1].store(max, Relaxed);
    STATS[1].start();
    P1_STARTED.store(1, Release);
    let mut mode = peer::WFE;
    let mut seen = u32::MAX;
    loop {
        let want = P1_WANT.load(Acquire);
        let sequence = want >> 16;
        if want != 0 && sequence != seen {
            seen = sequence;
            match want & 0xff {
                peer::HOLD => hold(&scmi, (want >> 8) & 0xff),
                peer::HALT => rp1_rt::status::stop(0x5242),
                peer_kind::COPY => {
                    let s = scmi.stats();
                    for (word, value) in
                        P1_COUNTS
                            .iter()
                            .zip([s.requests, s.duplicates, s.spurious57])
                    {
                        word.store(value, Relaxed);
                    }
                    let unhandled = rp1_rt::interrupt::unhandled().map_or(0, |(_, n)| n);
                    P1_UNHANDLED.store(unhandled, Relaxed);
                }
                kind => mode = kind,
            }
            P1_DONE.store(sequence, Release);
        }
        match mode {
            peer::SRAM => busy_sram(),
            _ => rp1_rt::wait_for_event(),
        }
    }
}
