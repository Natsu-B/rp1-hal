//! R2-0: which line can proc0 use to relay an SCMI request to proc1? (STATIC / HW 未検証)
//!
//! Stages, write set, gates and outcomes are in README.md (the R2-0 specification with its
//! amendment). proc0 runs P0, P1 (launch), P2, PA and PB1 inside the platform init, after the log
//! and before the PCIe endpoint, so Linux cannot reach RP1 yet. After the link, Linux writes one
//! command per stage (L0, LA, LH, LB1, LB2, L9) to the lab COMMAND word. proc0 serves SCMI in
//! every stage, as in every image.
//!
//! Every register write is a function of `w`. proc1 marks each of its accesses in `STARTED`
//! before it and in `DONE` after it; a mark without the other after 200 ms ends the run
//! (`RELAY_STALL`).
#![no_std]
#![no_main]

mod w;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{log, platform, timer::Timer};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

// ---- Reads (none of them has a side effect; README.md lists them) ----

const B1: u32 = 0x400d_4000;
const B0: u32 = 0x400d_0000;
/// Bank words from INTR: INTR, PROC0_INTE/F/S, PROC1_INTE/F/S, PCIE_INTE/F/S (0x100..0x124).
const INTR: u32 = 0x100;
const PROC0_INTS: u32 = 0x10c;
const PROC1_INTE: u32 = 0x110;
const PROC1_INTF: u32 = 0x114;
const PROC1_INTS: u32 = 0x118;
const PCIE_INTS: u32 = 0x124;
/// PCIE_APBS INTSTATL: raw source level of MSI-X vectors 0..31 (regdb pcie-apbs.toml: plain
/// read, no writer). Bit 1 = IO_BANK1's PCIe output (Linux vector 1), bit 0 = IO_BANK0's.
const INTSTATL: u32 = 0x4010_8108;
const ISER0: u32 = 0xe000_e100;
const ISER1: u32 = 0xe000_e104;
const ISPR0: u32 = 0xe000_e200;
const ISPR1: u32 = 0xe000_e204;
const IABR0: u32 = 0xe000_e300;
const IABR1: u32 = 0xe000_e304;
const VTOR: u32 = 0xe000_ed08;
/// PCIE_APBS MONITOR2 (read by the platform init's warm check); bit 20: the link is up.
const MONITOR2: u32 = 0x4010_81a4;
const LINK_UP: u32 = 1 << 20;

fn rd(address: u32) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn now() -> u32 {
    Timer::new().now_32().ticks()
}

fn ipsr() -> u32 {
    let value: u32;
    unsafe {
        core::arch::asm!("mrs {}, IPSR", out(reg) value, options(nomem, nostack, preserves_flags))
    };
    value
}

unsafe extern "C" {
    fn __rp1_default_irq();
    fn __rp1_p1_IO_BANK1();
    fn __rp1_p1_PROC_MISC();
}

// ---- Limits ----

const STALL_US: u32 = 200_000;
const ALIVE_US: u32 = 100_000;
const PULSES: u32 = 3;
const CONTROL_US: u32 = 1_000;
const ENTRY_US: u32 = 1_000;
const LH_FORCES: u32 = 1_000;
const LH_PACE_US: u32 = 1_000;
const LH_REQUESTS: u32 = 360;
const LH_CAP_US: u32 = 3_500_000;
const LB2_PENDS: u32 = 1_000;
const LB2_REQUESTS: u32 = 120;
const LB2_WATCH_US: u32 = 3_000_000;
const EMPTY_RUN: u32 = 16;

// ---- Host commands (lab word, link page + 0x28) ----

const COMMAND: *mut u32 = (rp1_proto::LINK_START + 0x28) as *mut u32;
/// `RUN | n` runs after-link stage n of `STAGES`. LB2 runs its writes only for `RUN | 4 |
/// APPROVE_B2`; `RUN | 4` alone reports `NOT_APPROVED`.
const RUN: u32 = 0x5230_0000;
const APPROVE_B2: u32 = 0xb200;
const STAGES: [&str; 6] = ["L0", "LA", "LH", "LB1", "LB2", "L9"];

// ---- Shared words (row WS) ----

/// proc0 -> proc1: `seq << 8 | op`, with `ARG`. proc1 answers with `RESPONSE = seq`.
#[unsafe(link_section = ".shared")]
static REQUEST: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static ARG: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RESPONSE: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RESULT: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static VALUES: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
/// proc1 thread's access marks, and its handlers' (bits 24..).
#[unsafe(link_section = ".shared")]
static STARTED: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static DONE: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H_STARTED: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H_DONE: AtomicU32 = AtomicU32::new(0);
/// proc1 at `main1`: the TIMER then `ALIVE_MAGIC`.
#[unsafe(link_section = ".shared")]
static ALIVE: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static T2: AtomicU32 = AtomicU32::new(0);
const ALIVE_MAGIC: u32 = 0xa11e_0001;
/// IRQ 1 handler counters (LH).
#[unsafe(link_section = ".shared")]
static FORCE_AT: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H1_ENTRIES: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H1_EMPTY: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H1_RUN: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H1_OFF: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H_IPSR_BAD: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H_STUCK: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static LAT_MAX: AtomicU32 = AtomicU32::new(0);
/// IRQ 57 handler counters (LB2).
#[unsafe(link_section = ".shared")]
static ARMED: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H57_ENTRIES: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static H57_UNEXPECTED: AtomicU32 = AtomicU32::new(0);

// ---- proc1 ----

/// proc1's accesses: one bit each in `STARTED` / `DONE`.
#[derive(Clone, Copy)]
enum Access {
    ReadIser0,
    ReadIser1,
    ReadIspr0,
    ReadIspr1,
    ReadIabr0,
    ReadIabr1,
    Icpr0,
    Ipr1,
    Iser0,
    Icer0,
    ReadVtor,
    ReadVector17,
    Vector17,
    Icpr1,
    Ipr57,
    Iser1,
    Ispr1,
    Icer1,
    ReadVector73,
    Vector73,
    // Handlers (bits 24..).
    HandlerReadIntf = 24,
    HandlerClear,
    HandlerReadback,
    HandlerIcer0,
    HandlerIcer1,
}

fn bits(word: &AtomicU32, bit: u32) {
    word.store(word.load(Relaxed) | bit, Release);
}

/// Mark, access, mark: proc1's thread.
fn access<T>(which: Access, run: impl FnOnce() -> T) -> T {
    let bit = 1 << which as u32;
    bits(&STARTED, bit);
    rp1_proto::barrier();
    let value = run();
    rp1_proto::barrier();
    bits(&DONE, bit);
    value
}

/// The same for proc1's handlers, in their own words: the thread never writes them while a
/// line of the probe is enabled.
fn handler_access<T>(which: Access, run: impl FnOnce() -> T) -> T {
    let bit = 1 << which as u32;
    bits(&H_STARTED, bit);
    rp1_proto::barrier();
    let value = run();
    rp1_proto::barrier();
    bits(&H_DONE, bit);
    value
}

fn dsb_isb() {
    unsafe { core::arch::asm!("dsb sy", "isb sy", options(nostack, preserves_flags)) };
}

/// proc1's handler of IRQ 1 in LH (vector 17, written at run time).
extern "C" fn on_irq1() {
    let entered = now();
    if ipsr() != 17 {
        H_IPSR_BAD.store(H_IPSR_BAD.load(Relaxed) + 1, Release);
    }
    let intf = handler_access(Access::HandlerReadIntf, || rd(B1 + PROC1_INTF));
    if intf & w::BIT_A != 0 {
        handler_access(Access::HandlerClear, w::wa_clr);
        if handler_access(Access::HandlerReadback, || rd(B1 + PROC1_INTF)) & w::BIT_A != 0 {
            H_STUCK.store(1, Release);
        }
        let latency = entered.wrapping_sub(FORCE_AT.load(Acquire));
        if latency > LAT_MAX.load(Relaxed) {
            LAT_MAX.store(latency, Relaxed);
        }
        H1_RUN.store(0, Relaxed);
        H1_ENTRIES.store(H1_ENTRIES.load(Relaxed) + 1, Release);
    } else {
        H1_EMPTY.store(H1_EMPTY.load(Relaxed) + 1, Release);
        let run = H1_RUN.load(Relaxed) + 1;
        H1_RUN.store(run, Relaxed);
        if run >= EMPTY_RUN {
            handler_access(Access::HandlerIcer0, w::wn_icer0);
            H1_OFF.store(1, Release);
        }
    }
    dsb_isb();
}

/// proc1's handler of IRQ 57 in LB2 (vector 73, written at run time). It never touches
/// PROC_EVENTS, 0xf8000008 or the SCMI shmem.
extern "C" fn on_irq57() {
    if ipsr() != 73 {
        H_IPSR_BAD.store(H_IPSR_BAD.load(Relaxed) + 1, Release);
    }
    if ARMED.load(Acquire) == 1 {
        ARMED.store(0, Relaxed);
        H57_ENTRIES.store(H57_ENTRIES.load(Relaxed) + 1, Release);
    } else {
        H57_UNEXPECTED.store(H57_UNEXPECTED.load(Relaxed) + 1, Release);
        handler_access(Access::HandlerIcer1, w::wc_icer1);
    }
    dsb_isb();
}

/// What proc1 does for proc0. Each op answers within its 200 ms bound or proc0 reports a stall.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Op {
    /// Reset the marks and counters (no line of the probe is enabled).
    Begin = 1,
    /// P2 set: ISER0/1, ISPR0/1, IABR0/1 into `VALUES`.
    Nvic,
    /// WN-icpr0 of line ARG (0 or 1), then ISPR0.
    ClearRead,
    ReadIspr0,
    /// WN-icpr0 of line ARG, 1 ms, ISPR0.
    Control,
    /// LH set-up: vector 17, IPR 1, ICPR0, ISER0. RESULT 0 or an error.
    ArmLine1,
    /// LH end: ICER0, ICPR0, vector 17 back.
    DisarmLine1,
    /// LB2 set-up: vector 73, IPR 57, ICPR1, ARMED = 0, ISER1.
    ArmLine57,
    /// One LB2 pend: ARMED = 1, ISPR1, wait 1 ms for the entry. RESULT 1 = entered.
    Pend57,
    /// LB2 end: ICER1, ICPR1, vector 73 back.
    DisarmLine57,
}
/// RESULT of the Arm ops.
const ARM_OK: u32 = 0;
const ARM_VTOR: u32 = 1;
const ARM_NOT_DEFAULT: u32 = 2;

fn read_ispr0() -> u32 {
    access(Access::ReadIspr0, || rd(ISPR0))
}

fn clear_line(line: u32) {
    if line == 0 {
        access(Access::Icpr0, w::wn_icpr0_line0)
    } else {
        access(Access::Icpr0, w::wn_icpr0_line1)
    }
}

/// The entry is still the default handler before the probe writes it (spec: abort if not).
fn vector_is_default(irq: u32, read: Access, original: unsafe extern "C" fn()) -> u32 {
    let vtor = access(Access::ReadVtor, || rd(VTOR));
    if vtor as usize != w::vector1_entry(0) as usize - 16 * 4 {
        return ARM_VTOR;
    }
    let entry = access(read, || unsafe { w::vector1_entry(irq).read_volatile() });
    let default = __rp1_default_irq as *const () as usize;
    if entry != default || original as *const () as usize != default {
        return ARM_NOT_DEFAULT;
    }
    ARM_OK
}

#[inline(never)]
fn run_op(op: u32) -> u32 {
    // Dispatch on the wire opcode so the jump table has a local bounds check.
    match op {
        value if value == Op::Begin as u32 => {
            // One store per word, so that the static check resolves each address.
            STARTED.store(0, Relaxed);
            DONE.store(0, Relaxed);
            H_STARTED.store(0, Relaxed);
            H_DONE.store(0, Relaxed);
            H1_ENTRIES.store(0, Relaxed);
            H1_EMPTY.store(0, Relaxed);
            H1_RUN.store(0, Relaxed);
            H1_OFF.store(0, Relaxed);
            H_IPSR_BAD.store(0, Relaxed);
            H_STUCK.store(0, Relaxed);
            LAT_MAX.store(0, Relaxed);
            H57_ENTRIES.store(0, Relaxed);
            H57_UNEXPECTED.store(0, Relaxed);
            0
        }
        value if value == Op::Nvic as u32 => {
            let reads = [
                (Access::ReadIser0, ISER0),
                (Access::ReadIser1, ISER1),
                (Access::ReadIspr0, ISPR0),
                (Access::ReadIspr1, ISPR1),
                (Access::ReadIabr0, IABR0),
                (Access::ReadIabr1, IABR1),
            ];
            for (i, (which, address)) in reads.into_iter().enumerate() {
                VALUES[i].store(access(which, || rd(address)), Relaxed);
            }
            0
        }
        value if value == Op::ClearRead as u32 => {
            clear_line(ARG.load(Relaxed));
            read_ispr0()
        }
        value if value == Op::ReadIspr0 as u32 => read_ispr0(),
        value if value == Op::Control as u32 => {
            clear_line(ARG.load(Relaxed));
            let start = now();
            while now().wrapping_sub(start) < CONTROL_US {}
            read_ispr0()
        }
        value if value == Op::ArmLine1 as u32 => {
            let check = vector_is_default(1, Access::ReadVector17, __rp1_p1_IO_BANK1);
            if check != ARM_OK {
                return check;
            }
            access(Access::Vector17, || w::wv_1(on_irq1 as *const () as usize));
            dsb_isb();
            access(Access::Ipr1, w::wn_ipr1);
            access(Access::Icpr0, w::wn_icpr0_line1);
            access(Access::Iser0, w::wn_iser0);
            dsb_isb();
            ARM_OK
        }
        value if value == Op::DisarmLine1 as u32 => {
            access(Access::Icer0, w::wn_icer0);
            dsb_isb();
            access(Access::Icpr0, w::wn_icpr0_line1);
            access(Access::Vector17, || {
                w::wv_1(__rp1_default_irq as *const () as usize)
            });
            dsb_isb();
            0
        }
        value if value == Op::ArmLine57 as u32 => {
            let check = vector_is_default(57, Access::ReadVector73, __rp1_p1_PROC_MISC);
            if check != ARM_OK {
                return check;
            }
            access(Access::Vector73, || {
                w::wv_57(on_irq57 as *const () as usize)
            });
            dsb_isb();
            access(Access::Ipr57, w::wc_ipr57);
            access(Access::Icpr1, w::wc_icpr1);
            ARMED.store(0, Release);
            access(Access::Iser1, w::wc_iser1);
            dsb_isb();
            ARM_OK
        }
        value if value == Op::Pend57 as u32 => {
            let before = H57_ENTRIES.load(Acquire);
            ARMED.store(1, Release);
            access(Access::Ispr1, w::wc_ispr1);
            dsb_isb();
            let start = now();
            while H57_ENTRIES.load(Acquire) == before {
                if now().wrapping_sub(start) > ENTRY_US {
                    ARMED.store(0, Release);
                    return 0;
                }
            }
            1
        }
        value if value == Op::DisarmLine57 as u32 => {
            access(Access::Icer1, w::wc_icer1);
            dsb_isb();
            access(Access::Icpr1, w::wc_icpr1);
            access(Access::Vector73, || {
                w::wv_57(__rp1_default_irq as *const () as usize)
            });
            dsb_isb();
            0
        }
        _ => u32::MAX,
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    T2.store(now(), Relaxed);
    ALIVE.store(ALIVE_MAGIC, Release);
    rp1_rt::send_event();
    let mut last = 0;
    loop {
        let request = REQUEST.load(Acquire);
        let seq = request >> 8;
        if seq == last {
            rp1_rt::wait_for_event();
            continue;
        }
        last = seq;
        let result = run_op(request & 0xff);
        RESULT.store(result, Relaxed);
        RESPONSE.store(seq, Release);
        rp1_rt::send_event();
    }
}

// ---- proc0 ----

/// Why the probe stopped for good. proc0 keeps serving SCMI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Abort {
    NoAlive,
    LineEnabled,
    Stall,
    Stuck,
}

/// proc0's probe state, in a static rather than a local so that every store of the probe's
/// functions has an address the static check resolves. proc0 only (proc1's DSRAM copy is never
/// used); `probe()` is called once per step, and no two of its borrows overlap.
struct ProbeCell(core::cell::UnsafeCell<Probe>);
unsafe impl Sync for ProbeCell {}
static PROBE: ProbeCell = ProbeCell(core::cell::UnsafeCell::new(Probe {
    nonce: 0,
    seq: 0,
    abort: None,
    a: Stop::Go,
    b: Stop::Go,
    b2: "NOT_RUN",
    pa_clean: false,
    pb1_clean: false,
    la_clean: false,
}));

fn probe() -> &'static mut Probe {
    unsafe { &mut *PROBE.0.get() }
}

struct Probe {
    nonce: u32,
    seq: u32,
    abort: Option<Abort>,
    /// Bank 1 / bank 0 writes still allowed this boot, and why not.
    a: Stop,
    b: Stop,
    b2: &'static str,
    /// The pre-link pulse stage of the bank passed every check (amendment P2).
    pa_clean: bool,
    pb1_clean: bool,
    la_clean: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Go,
    Stopped(&'static str),
}

impl Stop {
    fn name(self) -> &'static str {
        match self {
            Stop::Go => "none",
            Stop::Stopped(reason) => reason,
        }
    }
}

fn requests() -> u32 {
    match rp1_hal::scmi::scmi_state() {
        rp1_hal::scmi::ScmiState::Serving { requests } => requests.into(),
        _ => u32::MAX,
    }
}

fn marks() -> (u32, u32) {
    (
        STARTED.load(Acquire) | H_STARTED.load(Acquire),
        DONE.load(Acquire) | H_DONE.load(Acquire),
    )
}

/// The end of every stage line.
fn done(result: &str) {
    let (started, done) = marks();
    log!(" result={result} started=0x{started:x} done=0x{done:x}\n").unwrap();
}

impl Probe {
    /// Has proc1 run `op`. On a stall it prints the line and sets the abort.
    fn proc1(&mut self, op: Op, arg: u32) -> Option<u32> {
        if self.abort.is_some() {
            return None;
        }
        self.seq += 1;
        ARG.store(arg, Relaxed);
        REQUEST.store(self.seq << 8 | op as u32, Release);
        rp1_rt::send_event();
        let start = now();
        while RESPONSE.load(Acquire) != self.seq {
            if now().wrapping_sub(start) > STALL_US {
                self.abort = Some(Abort::Stall);
                return None;
            }
        }
        Some(RESULT.load(Relaxed))
    }

    fn stall_line(&self, stage: &str) {
        let (started, done) = marks();
        log!("RELAY_STALL {stage} started=0x{started:x} done=0x{done:x}\n").unwrap();
    }
}

/// P0 / L0 / L9 reads of proc0.
#[derive(Clone, Copy)]
struct Banks {
    b1: [u32; 10],
    b0_intr: u32,
    b0_p1: [u32; 3],
    p0_iser0: u32,
    p0_ispr0: u32,
    intstatl: u32,
    monitor2: u32,
}

impl Banks {
    fn read() -> Self {
        let mut b1 = [0; 10];
        for (i, word) in b1.iter_mut().enumerate() {
            *word = rd(B1 + INTR + 4 * i as u32);
        }
        Self {
            b1,
            b0_intr: rd(B0 + INTR),
            b0_p1: [
                rd(B0 + PROC1_INTE),
                rd(B0 + PROC1_INTF),
                rd(B0 + PROC1_INTS),
            ],
            p0_iser0: rd(ISER0),
            p0_ispr0: rd(ISPR0),
            intstatl: rd(INTSTATL),
            monitor2: rd(MONITOR2),
        }
    }
    /// G-A: bank-1 PROC1_INTE, PROC1_INTF and PROC1_INTS all 0.
    fn gate_a(&self) -> bool {
        self.b1[4] | self.b1[5] | self.b1[6] == 0
    }
    /// G-B: bit 27 of bank-0 PROC1_INTE/F/S all 0.
    fn gate_b(&self) -> bool {
        (self.b0_p1[0] | self.b0_p1[1] | self.b0_p1[2]) & w::BIT_B == 0
    }
    fn print(&self) {
        let names = [
            "b1_intr",
            "b1_p0_inte",
            "b1_p0_intf",
            "b1_p0_ints",
            "b1_p1_inte",
            "b1_p1_intf",
            "b1_p1_ints",
            "b1_pcie_inte",
            "b1_pcie_intf",
            "b1_pcie_ints",
        ];
        for (name, value) in names.iter().zip(self.b1) {
            log!(" {name}=0x{value:x}").unwrap();
        }
        log!(
            " b0_intr=0x{:x} b0_p1_inte=0x{:x} b0_p1_intf=0x{:x} b0_p1_ints=0x{:x} p0_iser0=0x{:x} p0_ispr0=0x{:x} intstatl=0x{:x} monitor2=0x{:x} gate_a={} gate_b={}",
            self.b0_intr,
            self.b0_p1[0],
            self.b0_p1[1],
            self.b0_p1[2],
            self.p0_iser0,
            self.p0_ispr0,
            self.intstatl,
            self.monitor2,
            u8::from(self.gate_a()),
            u8::from(self.gate_b()),
        )
        .unwrap();
    }
}

/// One bank of the pulse stages.
#[derive(Clone, Copy)]
struct Bank {
    set: fn(),
    clear: fn(),
    base: u32,
    bit: u32,
    /// Line of the bank in both cores' NVIC (bit in ISPR0) and its number.
    line: u32,
    line_number: u32,
    /// INTSTATL bit of the bank's MSI-X vector.
    msix: u32,
}
const BANK_A: Bank = Bank {
    set: w::wa_set,
    clear: w::wa_clr,
    base: B1,
    bit: w::BIT_A,
    line: w::LINE1,
    line_number: 1,
    msix: 1 << 1,
};
const BANK_B: Bank = Bank {
    set: w::wb_set,
    clear: w::wb_clr,
    base: B0,
    bit: w::BIT_B,
    line: w::LINE0,
    line_number: 0,
    msix: 1 << 0,
};

impl Bank {
    /// After the CLR: bank 1 must read 0 in both words (its gate required that), bank 0 in its bit.
    fn released(&self) -> bool {
        let mask = if self.base == B1 { u32::MAX } else { self.bit };
        (rd(self.base + PROC1_INTF) | rd(self.base + PROC1_INTS)) & mask == 0
    }
}

#[derive(Default)]
struct Pulses {
    pulses: u32,
    delivered: u32,
    p0_leak: u32,
    pcie: u32,
    msix: u32,
    msix_before: u32,
    intf_set: u32,
    ints_set: u32,
    p0_ints: u32,
    released: u32,
    after: u32,
    control: Option<u32>,
    quick: Option<(bool, bool, bool)>,
}

impl Pulses {
    /// Every check of the amendment's rule P2 passed.
    fn clean(&self) -> bool {
        self.pulses == PULSES
            && self.delivered == PULSES
            && self.intf_set == PULSES
            && self.ints_set == PULSES
            && self.released == PULSES
            && self.p0_leak | self.pcie | self.msix | self.msix_before | self.p0_ints | self.after
                == 0
            && self.control == Some(0)
            && self
                .quick
                .is_none_or(|(msix, before, intf)| !msix && !before && intf)
    }

    fn print(&self, result: &str) {
        log!(
            " pulses={} delivered={} p0_leak={} pcie={} msix={} msix_before={} intf_set={} ints_set={} p0_ints={} released={} after={}",
            self.pulses,
            self.delivered,
            self.p0_leak,
            self.pcie,
            self.msix,
            self.msix_before,
            self.intf_set,
            self.ints_set,
            self.p0_ints,
            self.released,
            self.after,
        )
        .unwrap();
        match self.control {
            Some(value) => log!(" control={}", u8::from(value != 0)),
            None => log!(" control=-"),
        }
        .unwrap();
        match self.quick {
            Some((msix, before, intf)) => log!(
                " quick_msix={} quick_before={} quick_intf={}",
                u8::from(msix),
                u8::from(before),
                u8::from(intf)
            ),
            None => log!(" quick_msix=- quick_before=- quick_intf=-"),
        }
        .unwrap();
        done(result);
    }
}

impl Probe {
    /// PA / PB1 / LA / LB1: (after the link, first one proc0-only pulse), then 3 pulses with
    /// proc1's reads, then the control. Returns the result word of the stage line.
    #[inline(never)]
    fn pulses(&mut self, bank: Bank, quick: bool, p: &mut Pulses) -> &'static str {
        let line = bank.line_number;
        if quick {
            // No wait between SET and CLR: the force is up for a few APB accesses only.
            let before = rd(INTSTATL) & bank.msix != 0;
            (bank.set)();
            let intf = rd(bank.base + PROC1_INTF) & bank.bit != 0;
            let msix = rd(INTSTATL) & bank.msix != 0;
            (bank.clear)();
            let released = bank.released();
            p.quick = Some((msix, before, intf));
            if !released {
                self.abort = Some(Abort::Stuck);
                return "STUCK";
            }
            if msix && !before {
                return "MSIX";
            }
            if before || !intf {
                return "QUICK_UNEXPECTED";
            }
        }
        for _ in 0..PULSES {
            let Some(before) = self.proc1(Op::ClearRead, line) else {
                return "STALL";
            };
            if before & bank.line != 0 {
                return "PENDING_BEFORE";
            }
            p.pulses += 1;
            p.msix_before += u32::from(rd(INTSTATL) & bank.msix != 0);
            (bank.set)();
            p.intf_set += u32::from(rd(bank.base + PROC1_INTF) & bank.bit != 0);
            p.ints_set += u32::from(rd(bank.base + PROC1_INTS) & bank.bit != 0);
            p.p0_ints += u32::from(rd(bank.base + PROC0_INTS) != 0);
            p.pcie += u32::from(rd(bank.base + PCIE_INTS) != 0);
            p.msix += u32::from(rd(INTSTATL) & bank.msix != 0);
            p.p0_leak += u32::from(rd(ISPR0) & bank.line != 0);
            let during = self.proc1(Op::ReadIspr0, 0);
            (bank.clear)();
            let released = bank.released();
            p.released += u32::from(released);
            let Some(during) = during else {
                return "STALL";
            };
            p.delivered += u32::from(during & bank.line != 0);
            if !released {
                self.abort = Some(Abort::Stuck);
                return "STUCK";
            }
            let Some(after) = self.proc1(Op::ClearRead, line) else {
                return "STALL";
            };
            p.after += u32::from(after & bank.line != 0);
        }
        let Some(control) = self.proc1(Op::Control, line) else {
            return "STALL";
        };
        p.control = Some(control & bank.line);
        "DONE"
    }

    fn stop(&self, bank: Bank) -> Stop {
        if bank.base == B1 { self.a } else { self.b }
    }

    fn set_stop(&mut self, bank: Bank, reason: &'static str) {
        let stop = if bank.base == B1 {
            &mut self.a
        } else {
            &mut self.b
        };
        if *stop == Stop::Go {
            *stop = Stop::Stopped(reason);
        }
    }

    /// One pulse stage with its gate. After the link it runs only if the bank's pre-link stage
    /// passed every check (amendment P2); otherwise `result=SKIPPED skip=PRELINK`.
    fn pulse_stage(&mut self, name: &str, bank: Bank, after_link: bool) -> bool {
        log!("RELAY_BEGIN {name}\n").unwrap();
        let begun = self.proc1(Op::Begin, 0).is_some();
        let prelink_clean = if bank.base == B1 {
            self.pa_clean
        } else {
            self.pb1_clean
        };
        let mut p = Pulses::default();
        let (result, skip) = match self.stop(bank) {
            _ if !begun => ("STALL", "-"),
            Stop::Stopped(reason) => ("SKIPPED", reason),
            Stop::Go if after_link && !prelink_clean => ("SKIPPED", "PRELINK"),
            Stop::Go => (self.pulses(bank, after_link, &mut p), "-"),
        };
        log!("RELAY_DONE {name} skip={skip}").unwrap();
        p.print(result);
        if self.abort == Some(Abort::Stall) {
            self.stall_line(name);
        }
        let clean = result == "DONE" && p.clean();
        if !clean {
            self.set_stop(
                bank,
                match result {
                    "DONE" => "UNCLEAN",
                    "SKIPPED" => skip,
                    other => other,
                },
            );
        }
        clean
    }

    fn nvic_line(&mut self) -> Option<[u32; 6]> {
        let _ = self.proc1(Op::Nvic, 0)?;
        let v: [u32; 6] = core::array::from_fn(|i| VALUES[i].load(Relaxed));
        log!(
            " p1_iser0=0x{:x} p1_iser1=0x{:x} p1_ispr0=0x{:x} p1_ispr1=0x{:x} p1_iabr0=0x{:x} p1_iabr1=0x{:x}",
            v[0], v[1], v[2], v[3], v[4], v[5]
        )
        .unwrap();
        Some(v)
    }

    /// P0 (before link) and L0 / L9 (after): proc0's reads, and in L0 / L9 proc1's P2 set.
    fn reads(&mut self, name: &str, with_proc1: bool) -> Banks {
        log!("RELAY_BEGIN {name}\n").unwrap();
        // proc1 is not running yet in P0.
        let begun = !with_proc1 || self.proc1(Op::Begin, 0).is_some();
        let banks = Banks::read();
        log!("RELAY_DONE {name}").unwrap();
        banks.print();
        if with_proc1 {
            if !begun || self.nvic_line().is_none() {
                log!(" requests={}", requests()).unwrap();
                done("STALL");
                self.stall_line(name);
                return banks;
            }
            log!(" requests={}", requests()).unwrap();
        }
        done("OK");
        banks
    }

    /// P1: launch proc1 and time it.
    fn launch(&mut self, core: &mut Proc0, launcher: rp1_rt::Proc1Launcher) {
        log!("RELAY_BEGIN P1\n").unwrap();
        let t0 = now();
        let launched = launch_proc1(core, launcher);
        let t1 = now();
        let mut alive = false;
        while now().wrapping_sub(t0) < ALIVE_US {
            if ALIVE.load(Acquire) == ALIVE_MAGIC {
                alive = true;
                break;
            }
        }
        let launch = if launched.is_ok() { "ok" } else { "err" };
        log!("RELAY_DONE P1 launch={launch} alive={}", u8::from(alive)).unwrap();
        if alive {
            let start = T2.load(Acquire).wrapping_sub(t0);
            log!(" launch_us={} start_us={start}", t1.wrapping_sub(t0)).unwrap();
            done("OK");
        } else {
            log!(" launch_us={} start_us=-", t1.wrapping_sub(t0)).unwrap();
            done("ABORT");
            self.abort = Some(Abort::NoAlive);
        }
    }

    /// P2: proc1's lines 0, 1 and 57 are disabled.
    fn p2(&mut self) {
        log!("RELAY_BEGIN P2\n").unwrap();
        let _ = self.proc1(Op::Begin, 0);
        log!("RELAY_DONE P2").unwrap();
        let Some(v) = self.nvic_line() else {
            done("STALL");
            self.stall_line("P2");
            return;
        };
        if v[0] & (w::LINE0 | w::LINE1) != 0 || v[1] & w::LINE57 != 0 {
            done("ABORT");
            self.abort = Some(Abort::LineEnabled);
        } else {
            done("OK");
        }
    }

    /// LH: proc1 handles IRQ 1; proc0 forces it once per ms until 1,000 forces and 360 SCMI
    /// requests (amendment P3), at most 3.5 s.
    #[inline(never)]
    fn lh(&mut self) {
        log!("RELAY_BEGIN LH\n").unwrap();
        let _ = self.proc1(Op::Begin, 0);
        let mut forces = 0;
        let (mut leak, mut msix, mut msix_before, mut by_p0) = (0, 0, 0, 0);
        let (mut begin, mut end) = (0, 0);
        let mut skip = "-";
        let result = match (self.abort, self.a, self.la_clean) {
            (Some(_), ..) => "STALL",
            (None, Stop::Stopped(reason), _) => {
                skip = reason;
                "SKIPPED"
            }
            (None, Stop::Go, false) => {
                skip = "LA";
                "SKIPPED"
            }
            (None, Stop::Go, true) => match self.proc1(Op::ArmLine1, 0) {
                None => "STALL",
                Some(ARM_VTOR) => "VTOR",
                Some(ARM_NOT_DEFAULT) => "VECTOR_NOT_DEFAULT",
                Some(_) => {
                    begin = requests();
                    let start = now();
                    let mut result = "DONE";
                    loop {
                        let served = requests().wrapping_sub(begin);
                        if forces >= LH_FORCES && served >= LH_REQUESTS {
                            break;
                        }
                        if now().wrapping_sub(start) >= LH_CAP_US {
                            result = "CAP";
                            break;
                        }
                        while now().wrapping_sub(start) < forces * LH_PACE_US {}
                        let entries = H1_ENTRIES.load(Acquire);
                        let before = rd(INTSTATL) & BANK_A.msix != 0;
                        msix_before += u32::from(before);
                        FORCE_AT.store(now(), Release);
                        w::wa_set();
                        let during = rd(INTSTATL) & BANK_A.msix != 0;
                        msix += u32::from(during && !before);
                        let waited = now();
                        let mut entered = true;
                        while H1_ENTRIES.load(Acquire) == entries {
                            if now().wrapping_sub(waited) > ENTRY_US {
                                entered = false;
                                break;
                            }
                        }
                        leak += u32::from(rd(ISPR0) & BANK_A.line != 0);
                        if !entered || rd(B1 + PROC1_INTF) & w::BIT_A != 0 {
                            w::wa_clr();
                            by_p0 += 1;
                        }
                        forces += 1;
                        if !BANK_A.released() || H_STUCK.load(Acquire) != 0 {
                            self.abort = Some(Abort::Stuck);
                            result = "STUCK";
                            break;
                        }
                        if !entered {
                            result = "HANDLER";
                            break;
                        }
                        if during && !before {
                            result = "MSIX";
                            break;
                        }
                    }
                    end = requests();
                    // The restore runs after a stuck force too: proc1's line is its own.
                    let abort = self.abort.take();
                    let restored = self.proc1(Op::DisarmLine1, 0);
                    self.abort = abort.or(self.abort);
                    if restored.is_none() { "STALL" } else { result }
                }
            },
        };
        log!(
            "RELAY_DONE LH skip={skip} forces={forces} entries={} empty={} self_off={} ipsr_bad={} p0_leak={leak} msix={msix} msix_before={msix_before} clr_by_p0={by_p0} lat_max_us={} requests_begin={begin} requests_end={end}",
            H1_ENTRIES.load(Acquire),
            H1_EMPTY.load(Acquire),
            H1_OFF.load(Acquire),
            H_IPSR_BAD.load(Acquire),
            LAT_MAX.load(Acquire),
        )
        .unwrap();
        done(result);
        if self.abort == Some(Abort::Stall) {
            self.stall_line("LH");
        }
        if result != "DONE" {
            self.set_stop(BANK_A, if result == "SKIPPED" { skip } else { result });
        }
    }

    /// LB2: proc1's line 57, only with the approval word.
    #[inline(never)]
    fn lb2(&mut self, approved: bool) {
        log!("RELAY_BEGIN LB2\n").unwrap();
        let _ = self.proc1(Op::Begin, 0);
        let (mut window, mut pends, mut begin, mut end) = (0, 0, 0, 0);
        let result = if self.abort.is_some() {
            "STALL"
        } else if !approved {
            "NOT_APPROVED"
        } else {
            match self.proc1(Op::ArmLine57, 0) {
                None => "STALL",
                Some(ARM_VTOR) => "VTOR",
                Some(ARM_NOT_DEFAULT) => "VECTOR_NOT_DEFAULT",
                Some(_) => {
                    begin = requests();
                    let start = now();
                    // Watch window: line 57 enabled on proc1, ARMED = 0, while Linux sends
                    // requests. It closes on 120 requests (amendment P3) or after 3 s.
                    while requests().wrapping_sub(begin) < LB2_REQUESTS
                        && now().wrapping_sub(start) < LB2_WATCH_US
                        && H57_UNEXPECTED.load(Acquire) == 0
                    {}
                    window = requests().wrapping_sub(begin);
                    let mut result = "DONE";
                    if H57_UNEXPECTED.load(Acquire) != 0 {
                        result = "DIRECT57";
                    } else {
                        while pends < LB2_PENDS {
                            match self.proc1(Op::Pend57, 0) {
                                None => {
                                    result = "STALL";
                                    break;
                                }
                                Some(0) => {
                                    result = "NO_ENTRY";
                                    break;
                                }
                                Some(_) => pends += 1,
                            }
                            if H57_UNEXPECTED.load(Acquire) != 0 {
                                result = "DIRECT57";
                                break;
                            }
                        }
                    }
                    end = requests();
                    if self.proc1(Op::DisarmLine57, 0).is_none() {
                        result = "STALL";
                    }
                    result
                }
            }
        };
        log!(
            "RELAY_DONE LB2 approved={} window_requests={window} pends={pends} entries={} unexpected={} ipsr_bad={} requests_begin={begin} requests_end={end}",
            u8::from(approved),
            H57_ENTRIES.load(Acquire),
            H57_UNEXPECTED.load(Acquire),
            H_IPSR_BAD.load(Acquire),
        )
        .unwrap();
        done(result);
        if self.abort == Some(Abort::Stall) {
            self.stall_line("LB2");
        }
        self.b2 = result;
    }

    fn summary(&self) {
        let abort = match self.abort {
            None => "none",
            Some(Abort::NoAlive) => "NO_ALIVE",
            Some(Abort::LineEnabled) => "LINE_ENABLED",
            Some(Abort::Stall) => "STALL",
            Some(Abort::Stuck) => "STUCK",
        };
        log!(
            "RELAY_SUMMARY abort={abort} a_stop={} b_stop={} b2={}\n",
            self.a.name(),
            self.b.name(),
            self.b2
        )
        .unwrap();
        let result = if self.abort.is_some() {
            "ABORTED"
        } else {
            "COMPLETE"
        };
        log!(
            "RELAY_END nonce={:08x} requests={} result={result}\n",
            self.nonce,
            requests()
        )
        .unwrap();
    }
}

fn hash(words: &[u32]) -> u32 {
    words
        .iter()
        .fold(0x811c_9dc5u32, |hash, word| {
            (hash ^ word).wrapping_mul(0x0100_0193)
        })
        .clamp(1, u32::MAX - 1)
}

/// P0 and P1 run in the log step of the platform init, the only step that holds `&mut Proc0`
/// (launch needs it); P2, PA and PB1 in the step after it. Nothing of the init runs between
/// the two (rp1-hal platform `prepare`), so all five stages are at the position of the sweep hook.
#[inline(never)]
fn before_link_p0_p1(core: &mut Proc0, launcher: rp1_rt::Proc1Launcher) {
    let probe = probe();
    // Not guaranteed to differ between boots this early, but it ties the lines of one boot.
    probe.nonce = hash(&[now(), rd(B1 + INTR), rd(B0 + INTR), now()]);
    log!("RELAY_START nonce={:08x}\n", probe.nonce).unwrap();
    let banks = probe.reads("P0", false);
    // A warm start (link already up) fails the init after these stages; no write before it.
    if banks.monitor2 & LINK_UP != 0 {
        probe.a = Stop::Stopped("WARM");
        probe.b = Stop::Stopped("WARM");
    }
    if !banks.gate_a() {
        probe.set_stop(BANK_A, "REFUSED");
    }
    if !banks.gate_b() {
        probe.set_stop(BANK_B, "REFUSED");
    }
    probe.launch(core, launcher);
}

#[inline(never)]
fn before_link_rest() {
    let probe = probe();
    if probe.abort.is_some() {
        return;
    }
    probe.p2();
    if probe.abort.is_some() {
        return;
    }
    probe.pa_clean = probe.pulse_stage("PA", BANK_A, false);
    if probe.abort.is_some() {
        return;
    }
    probe.pb1_clean = probe.pulse_stage("PB1", BANK_B, false);
}

/// Waits for the command of after-link stage `stage`; other words are ignored.
fn command(stage: usize) -> u32 {
    let run = RUN | stage as u32;
    loop {
        let word = unsafe { COMMAND.read_volatile() };
        if word == run || (stage == 4 && word == run | APPROVE_B2) {
            return word;
        }
        core::hint::spin_loop();
    }
}

#[inline(never)]
fn after_link() {
    let probe = probe();
    for (stage, name) in STAGES.into_iter().enumerate() {
        let word = command(stage);
        match stage {
            0 => {
                let banks = probe.reads(name, true);
                if probe.a == Stop::Go && !banks.gate_a() {
                    probe.a = Stop::Stopped("REFUSED_AFTER_LINK");
                }
                if probe.b == Stop::Go && !banks.gate_b() {
                    probe.b = Stop::Stopped("REFUSED_AFTER_LINK");
                }
            }
            1 => probe.la_clean = probe.pulse_stage(name, BANK_A, true),
            2 => probe.lh(),
            3 => {
                probe.pulse_stage(name, BANK_B, true);
            }
            4 => probe.lb2(word == RUN | 4 | APPROVE_B2),
            _ => {
                probe.reads(name, true);
            }
        }
        if probe.abort.is_some() {
            return;
        }
    }
}

/// rp1-rt's launch, kept out of the probe's functions so that the static check can tell the
/// runtime's stores (proc1's boot registers and reset) from the probe's.
#[inline(never)]
fn launch_proc1(
    core: &mut Proc0,
    launcher: rp1_rt::Proc1Launcher,
) -> Result<rp1_rt::Launched, rp1_rt::LaunchError> {
    launcher.launch(core)
}

/// The platform bring-up: `Token::__prepare_before_link` with the generated log step
/// (`rp1::log::init`), as the generated `__prepare_before_link` calls it, then
/// `Prepared::start`. The log step also holds `&mut Proc0`, which the launch needs; the hook
/// after it does not (rp1-hal platform `prepare`: nothing runs between the two). The product code is inlined here and nowhere else
/// in the probe's functions.
#[inline(never)]
fn platform_init(
    core: &mut Proc0,
    token: platform::Token,
    launcher: rp1_rt::Proc1Launcher,
) -> Result<platform::System, platform::InitError> {
    token
        .__prepare_before_link(
            core,
            |core| {
                rp1::log::init(core)?;
                before_link_p0_p1(core, launcher);
                Ok(())
            },
            |_clocks| before_link_rest(),
        )
        .and_then(|prepared| prepared.start())
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    // The lab COMMAND word starts at 0, before Linux can reach it.
    unsafe { COMMAND.write_volatile(0) };
    rp1_proto::barrier();
    let sys = platform_init(&mut core, p.platform, p.proc1);
    let sys = sys.unwrap_or_else(|e| {
        let _ = log!("PLAT_INIT ok=0 {:?}\n", e);
        panic!("platform init failed")
    });
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let (aborted, nonce) = (probe().abort.is_some(), probe().nonce);
    let state = if aborted { "ABORTED" } else { "RUN" };
    log!("RELAY_READY nonce={nonce:08x} state={state}\n").unwrap();
    if !aborted {
        after_link();
    }
    probe().summary();
    loop {
        rp1_rt::wait_for_event();
    }
}
