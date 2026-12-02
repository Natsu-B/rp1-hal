//! The peer brackets terminal status while configurable interrupts are masked.

use core::{
    sync::atomic::{AtomicU32, Ordering},
    task::{RawWaker, RawWakerVTable, Waker},
};
use rp1_hal::pac::dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE, ch, common, int};
use rp1_rt::shared;

use super::{CTRL, Checked, score, status, terminal_code, until};

const ISPR1: usize = 0xe000_e204;
const ICPR1: usize = 0xe000_e284;
const ISER1: usize = 0xe000_e104;
const IRQ40: u32 = 1 << 8;
const CAPTURE_US: u32 = 1_150;

const fn values<const N: usize>() -> [AtomicU32; N] {
    [const { AtomicU32::new(0) }; N]
}

struct Exchange {
    command: AtomicU32,
    state: AtomicU32,
    stimulus: AtomicU32,
    before: [AtomicU32; 8],
    after: [AtomicU32; 8],
    pending: AtomicU32,
    other_isr: AtomicU32,
    stack_free: AtomicU32,
}

// Each shared word has one writer. All synchronization uses loads and stores.
unsafe impl rp1_proto::SharedSafe for Exchange {}

#[shared]
static EXCHANGE: Exchange = Exchange {
    command: AtomicU32::new(0),
    state: AtomicU32::new(0),
    stimulus: AtomicU32::new(0),
    before: values(),
    after: values(),
    pending: AtomicU32::new(0),
    other_isr: AtomicU32::new(0),
    stack_free: AtomicU32::new(0),
};

// Core-local, cleared in thread mode only when every channel signal is masked.
static ARRIVAL: [AtomicU32; 8] = values();
static ENTRY: [AtomicU32; 8] = values();
static NOTICES: [AtomicU32; 8] = values();
static ACKS: [AtomicU32; 8] = values();
static WAKES: [AtomicU32; 8] = values();
pub(super) static ACK: score::AckWatch = score::AckWatch::new();
static PAIRED: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "register-diagnostic")]
static ENTRIES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "register-diagnostic")]
static FAULT_CHEN: AtomicU32 = AtomicU32::new(0);
pub(super) fn tick() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

const SYST_CSR: usize = 0xe000_e010;

/// Free-running core cycles on SysTick, which counts down. This M3 has no DWT counter.
pub(super) fn start_cycles() {
    write(SYST_CSR + 4, 0x00ff_ffff);
    write(SYST_CSR + 8, 0);
    write(SYST_CSR, 5);
}

pub(super) fn cycles() -> u32 {
    read(SYST_CSR + 8)
}

pub(super) fn cycles_between(start: u32, end: u32) -> u32 {
    start.wrapping_sub(end) & 0x00ff_ffff
}

pub(super) const fn channel(n: u8) -> usize {
    BASE + CHANNEL_BASE + CHANNEL_STRIDE * n as usize
}

pub(super) fn read(addr: usize) -> u32 {
    unsafe { (addr as *const u32).read_volatile() }
}

pub(super) fn write(addr: usize, value: u32) {
    unsafe { (addr as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}

pub(super) fn observe_irq(dispatch: impl FnOnce() -> u16) {
    #[cfg(feature = "register-diagnostic")]
    if super::register_diagnostic::is_raw() {
        return super::register_diagnostic::interrupt();
    }
    let (entry, arrival) = (cycles(), tick());
    ACK.irq(registers, cycles);
    #[cfg(feature = "register-diagnostic")]
    ENTRIES.store(ENTRIES.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    let expected = read(BASE + common::INTSTATUS) & EXCHANGE.command.load(Ordering::Acquire) & 0xff;
    #[cfg(feature = "register-diagnostic")]
    if expected & 0x80 != 0 && status(7) & rp1_hal::pac::dw_axi_dmac::int::SRC_DEC_ERR != 0 {
        FAULT_CHEN.store(read(BASE + common::CHEN), Ordering::Relaxed);
    }
    // Give the peer one round of its loop (8-9 us) to read terminal status before the dispatcher
    // clears it. A missed stop would leave it the request ACK's.
    let _ = until(20, || {
        (0..8).all(|n| expected & (1 << n) == 0 || EXCHANGE.after[n].load(Ordering::Relaxed) != 0)
    });
    let fired = dispatch();
    let mask = fired as u8;
    let concurrent = u32::from(mask) & expected;
    if concurrent.count_ones() > 1 {
        PAIRED.store(concurrent, Ordering::Relaxed);
    }
    for n in 0..8 {
        if fired & (1 << (n + 8)) != 0 {
            ACKS[n].store(ACKS[n].load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        if mask & (1 << n) == 0 {
            continue;
        }
        let count = NOTICES[n].load(Ordering::Relaxed);
        if count == 0 {
            ARRIVAL[n].store(arrival, Ordering::Relaxed);
            ENTRY[n].store(entry, Ordering::Relaxed);
        }
        NOTICES[n].store(count + 1, Ordering::Release);
    }
}

#[cfg(feature = "register-diagnostic")]
pub(super) fn notices(n: u8) -> u32 {
    NOTICES[usize::from(n)].load(Ordering::Acquire)
}

#[cfg(feature = "register-diagnostic")]
pub(super) fn entries() -> u32 {
    ENTRIES.load(Ordering::Relaxed)
}

#[cfg(feature = "register-diagnostic")]
pub(super) fn fault_chen() -> u32 {
    FAULT_CHEN.load(Ordering::Relaxed)
}

/// Channel 0, with the low word of its block's source.
pub(super) fn registers() -> score::Registers {
    score::Registers {
        source: read(channel(0) + ch::SAR),
        enabled: read(BASE + common::CHEN) & 1 != 0,
        done: status(0) & int::DMA_TFR_DONE != 0,
    }
}

/// Payload and request ACK deliveries of IRQ40 for this channel.
pub(super) fn deliveries(n: u8) -> u32 {
    let n = usize::from(n);
    NOTICES[n].load(Ordering::Acquire) + ACKS[n].load(Ordering::Acquire)
}

pub(super) fn acks(n: u8) -> u32 {
    ACKS[usize::from(n)].load(Ordering::Acquire)
}

pub(super) fn wakes(n: u8) -> u32 {
    WAKES[n as usize].load(Ordering::Acquire)
}

pub(super) fn waker(n: u8) -> Waker {
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake, |_| {});
    unsafe fn clone(data: *const ()) -> RawWaker {
        RawWaker::new(data, &VTABLE)
    }
    unsafe fn wake(data: *const ()) {
        let word = unsafe { &*data.cast::<AtomicU32>() };
        word.store(word.load(Ordering::Relaxed) + 1, Ordering::Release);
    }
    unsafe {
        Waker::from_raw(RawWaker::new(
            (&raw const WAKES[n as usize]).cast(),
            &VTABLE,
        ))
    }
}

/// A command without channels: scan the peer's stack. The scan of a stack of several KiB takes
/// longer than `collect` waits, so it is not part of an observation.
const SCAN_STACK: u32 = 1 << 31;

/// Zero if the peer does not answer.
pub(super) fn peer_stack_free() -> u32 {
    EXCHANGE.command.store(SCAN_STACK, Ordering::Release);
    rp1_rt::send_event();
    let scanned = until(10_000, || EXCHANGE.state.load(Ordering::Acquire) == 2);
    let free = EXCHANGE.stack_free.load(Ordering::Relaxed);
    let idle = release_peer();
    if scanned && idle { free } else { 0 }
}

fn release_peer() -> bool {
    EXCHANGE.command.store(0, Ordering::Release);
    rp1_rt::send_event();
    until(300, || EXCHANGE.state.load(Ordering::Acquire) == 0)
}

pub(super) fn peer(stack: &super::stack_watermark::Watermark) -> ! {
    // IRQ40 stays disabled by the peer's ownership policy. Pending is sampled
    // independently of the ISR entry counter.
    assert_eq!(read(ISER1) & IRQ40, 0);
    loop {
        let command = loop {
            let command = EXCHANGE.command.load(Ordering::Acquire);
            if command != 0 {
                break command;
            }
            rp1_rt::wait_for_event();
        };
        if command == SCAN_STACK {
            EXCHANGE
                .stack_free
                .store(stack.free_bytes() as u32, Ordering::Relaxed);
        } else {
            rp1_rt::interrupt::__primask_free(|| capture(command));
        }
        // A delivery on the disabled peer line would run the default vector.
        if let Some((_, count)) = rp1_rt::interrupt::unhandled() {
            EXCHANGE.other_isr.store(count, Ordering::Relaxed);
        }
        EXCHANGE.state.store(2, Ordering::Release);
        rp1_rt::send_event();
        while EXCHANGE.command.load(Ordering::Acquire) != 0 {
            rp1_rt::wait_for_event();
        }
        EXCHANGE.state.store(0, Ordering::Release);
        rp1_rt::send_event();
    }
}

fn capture(command: u32) {
    let channels = command & 0xff;
    let release = (command >> 8) & 15;
    let delay = command >> 12;
    let start = tick();
    let mut pending = 0;
    let mut released = false;
    let mut grouped = false;
    let mut stimulus_at = None;
    write(ICPR1, IRQ40);
    for n in 0..8 {
        EXCHANGE.before[n].store(start, Ordering::Relaxed);
        EXCHANGE.after[n].store(0, Ordering::Relaxed);
    }
    EXCHANGE.state.store(1, Ordering::Release);
    rp1_rt::send_event();

    let mut remaining = channels;
    while tick().wrapping_sub(start) < CAPTURE_US
        && EXCHANGE.command.load(Ordering::Acquire) != u32::MAX
    {
        for n in 0..8 {
            let bit = 1 << n;
            if channels & bit == 0 {
                continue;
            }
            if remaining & bit != 0 {
                let before = tick();
                if terminal_code(n) != 0 {
                    EXCHANGE.after[n as usize].store(tick(), Ordering::Relaxed);
                    remaining &= !bit;
                } else {
                    EXCHANGE.before[n as usize].store(before, Ordering::Relaxed);
                }
            }
        }
        pending |= read(ISPR1) & IRQ40;
        let stimulus = EXCHANGE.stimulus.load(Ordering::Acquire);
        #[cfg(feature = "register-diagnostic")]
        let wait_for_terminal = stimulus == Stimulus::IrqAfterTerminal as u32;
        #[cfg(not(feature = "register-diagnostic"))]
        let wait_for_terminal = false;
        let stop = stimulus == Stimulus::Stop as u32;
        if !released
            && stimulus != 0
            && (release != 0 || stimulus == Stimulus::Irq as u32 || stop || wait_for_terminal)
        {
            let handoff = *stimulus_at.get_or_insert_with(tick);
            if tick().wrapping_sub(handoff) >= delay {
                if wait_for_terminal {
                    // The owner held IRQ40 before start so the peer can witness terminal.
                    grouped = true;
                } else if channels.count_ones() == 2 {
                    // Present both latched terminal conditions at the same IRQ assertion.
                    write(BASE + common::CFG, common::CFG_DMAC_EN);
                    grouped = true;
                }
                if release != 0 {
                    write(CTRL, release | (release << 8));
                }
                if stop {
                    write(BASE + common::CHEN, channels << common::CHEN_WE_SHIFT);
                }
                if stimulus == Stimulus::Irq as u32 {
                    let before = tick();
                    write(BASE + common::CFG, common::CFG_DMAC_EN | common::CFG_INT_EN);
                    // The hold is the fixture's own. A held terminal can be delivered from here.
                    if remaining == 0 {
                        hold_ended(channels, before, tick());
                    }
                }
                released = true;
            }
        }
        if grouped && remaining == 0 {
            write(BASE + common::CFG, common::CFG_DMAC_EN | common::CFG_INT_EN);
            grouped = false;
        }
    }
    let stimulus = EXCHANGE.stimulus.load(Ordering::Relaxed);
    let held = stimulus == Stimulus::Irq as u32;
    #[cfg(feature = "register-diagnostic")]
    let held = held || stimulus == Stimulus::IrqAfterTerminal as u32;
    if grouped || (!released && held) {
        write(BASE + common::CFG, common::CFG_DMAC_EN | common::CFG_INT_EN);
    }
    if release != 0 {
        write(CTRL, 0);
    }
    EXCHANGE.pending.store(pending, Ordering::Relaxed);
}

fn hold_ended(channels: u32, before: u32, after: u32) {
    for n in 0..8 {
        if channels & (1 << n) != 0 {
            EXCHANGE.before[n].store(before, Ordering::Relaxed);
            EXCHANGE.after[n].store(after, Ordering::Relaxed);
        }
    }
}

#[inline(never)]
pub(super) fn begin(channels: u8, release: u8, delay: u32) -> Checked<Observation> {
    for n in 0..8 {
        if channels & (1 << n) != 0 {
            super::check(status(n) == 0, "stale DMA status")?;
        }
        ARRIVAL[n as usize].store(0, Ordering::Relaxed);
        NOTICES[n as usize].store(0, Ordering::Relaxed);
        ACKS[n as usize].store(0, Ordering::Relaxed);
        WAKES[n as usize].store(0, Ordering::Relaxed);
    }
    PAIRED.store(0, Ordering::Relaxed);
    #[cfg(feature = "register-diagnostic")]
    ENTRIES.store(0, Ordering::Relaxed);
    EXCHANGE.stimulus.store(0, Ordering::Relaxed);
    EXCHANGE.command.store(
        u32::from(channels) | (u32::from(release) << 8) | (delay << 12),
        Ordering::Release,
    );
    rp1_rt::send_event();
    super::check(
        until(500, || EXCHANGE.state.load(Ordering::Acquire) == 1),
        "peer arm",
    )?;
    Ok(Observation)
}

#[derive(Clone, Copy)]
pub(super) enum Stimulus {
    None,
    Pio,
    Irq,
    Stop,
    #[cfg(feature = "register-diagnostic")]
    IrqAfterTerminal,
}

impl Stimulus {
    pub(super) fn handoff(self) {
        if !matches!(self, Self::None) {
            EXCHANGE.stimulus.store(self as u32, Ordering::Release);
        }
    }
}

pub(super) struct Observation;

impl Observation {
    pub(super) fn hold_irq(&self) {
        // Short blocks can finish before the thread even obtains the transfer handle.
        write(BASE + common::CFG, common::CFG_DMAC_EN);
    }

    #[inline(never)]
    pub(super) fn collect(self) -> Checked<Capture> {
        EXCHANGE.command.store(u32::MAX, Ordering::Release);
        rp1_rt::send_event();
        let captured = until(300, || EXCHANGE.state.load(Ordering::Acquire) == 2);
        let result = Capture {
            before: core::array::from_fn(|i| EXCHANGE.before[i].load(Ordering::Relaxed)),
            after: core::array::from_fn(|i| EXCHANGE.after[i].load(Ordering::Relaxed)),
            pending: EXCHANGE.pending.load(Ordering::Relaxed),
            other: EXCHANGE.other_isr.load(Ordering::Acquire),
            paired: PAIRED.load(Ordering::Relaxed),
            arrival: core::array::from_fn(|i| ARRIVAL[i].load(Ordering::Relaxed)),
            entry: core::array::from_fn(|i| ENTRY[i].load(Ordering::Relaxed)),
            acks: core::array::from_fn(|i| ACKS[i].load(Ordering::Relaxed)),
            notices: core::array::from_fn(|i| NOTICES[i].load(Ordering::Acquire)),
        };
        let idle = release_peer();
        super::check(captured, "peer capture")?;
        super::check(idle, "peer idle")?;
        Ok(result)
    }
}

pub(super) struct Capture {
    pub before: [u32; 8],
    pub after: [u32; 8],
    pub pending: u32,
    pub other: u32,
    pub paired: u32,
    pub arrival: [u32; 8],
    pub entry: [u32; 8],
    pub acks: [u32; 8],
    pub notices: [u32; 8],
}
