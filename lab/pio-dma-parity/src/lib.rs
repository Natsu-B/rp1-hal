//! Shared parts of the PIO DMA images in `src/bin`: register helpers, the payload pattern and
//! its checks and the trigger. The register access, the checksummed UART0 log and the stack
//! watermark come from `lab-support`.
#![no_std]

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::uart0::write_log(format_args!($($arg)*)) };
}

pub mod tx_disconnect;

pub use lab_support::{
    Checked, check, elapsed, park, regs, regs::dma_reg, stack_watermark, tick, uart0, until,
};

/// Read one of this fixture's registers: the PIO, DMA, GPIO pad and IO, and UART0 registers
/// its images name. Each image's core hand-off (trigger, monitor request, park) decides which
/// core accesses a register at a time.
pub fn read(address: usize) -> u32 {
    // SAFETY: the callers name only those mapped, aligned registers.
    unsafe { lab_support::read(address) }
}

/// Write one of this fixture's registers (see [`read`]).
pub fn write(address: usize, value: u32) {
    // SAFETY: as for `read`; the image owns these registers while it runs the probe.
    unsafe { lab_support::write(address, value) }
}
use rp1_hal::{
    dma::{Error, Lease, PioFifo, PioTransfer},
    pio::{InstalledProgram, Irq, MovStatus, PIOBuilder, Rx, UninitStateMachine},
    timer::{Deadline, Instant, Timer},
};

/// The declaration's DMA mode: one pool slot, PIO requests.
pub type DmaMode = rp1_hal::dma::Polled<1, rp1_hal::dma::PioRequests>;
pub type Dma<const N: u8> = rp1_hal::dma::Channel<N, DmaMode>;
pub type Ping = rp1_link::Server<u32, u32>;
pub type FifoIrq = Irq<1, 3>;
pub type RxDma<const N: u8> = PioFifo<Rx<N, FifoIrq>>;
pub type Sm<const N: u8> = UninitStateMachine<N, FifoIrq>;

pub const WORDS: [usize; 5] = [1, 7, 8, 9, 257];
pub const SLOT: usize = 1040;
pub const DREQ_EN: u32 = 1 << 31;
pub const CANARY: u32 = 0;
pub const GUARD: [u8; 4] = [0x5a; 4];
pub const PREFILL: u32 = 0xffff_ffff;
pub const WINDOW: u32 = 1_000;
pub const COMPLETION: u32 = 10_000;
pub const PHASE_LIMIT: u32 = 30_000_000;

pub fn wait_for_trigger(ping: &mut Ping) {
    loop {
        let mut triggered = false;
        let _ = ping
            .serve(1, |word| {
                triggered = true;
                word
            })
            .unwrap_or_else(|_| panic!("phase trigger failed"));
        if triggered {
            return;
        }
    }
}

/// The STATUS comparator of the echo programs: `jmp !y receive` runs once TX holds a word.
pub const ECHO_STATUS: MovStatus = MovStatus::TxLessThan(1);

pub fn level(sm: u8, rx: bool) -> u32 {
    (read(regs::pio_flevel()) >> (sm * 8 + u8::from(rx) * 4)) & 15
}

pub fn deadline(us: u32) -> Deadline {
    Deadline::at(Instant::from_ticks(
        Timer::new().now().ticks() + u64::from(us),
    ))
}

pub fn dma_error<T>(result: Result<T, Error>, stage: &'static str) -> Checked<T> {
    result.map_err(|error| log_dma_error(error, stage))
}

#[cold]
#[inline(never)]
pub fn log_dma_error(error: Error, stage: &'static str) -> &'static str {
    let _ = log!("PIO_D_DMA_ERROR stage={stage} error={error:?}\n");
    stage
}

pub fn seed<const SM: u8>(run: u32, trial: u32, n: usize, rx: bool) -> u32 {
    (run << 24) | (u32::from(SM) << 22) | (u32::from(rx) << 21) | ((n as u32) << 8) | trial
}

#[inline]
pub fn word(seed: u32, index: usize) -> u32 {
    let key = seed.rotate_left(13) ^ (index as u32).wrapping_mul(0x9e37_79b9);
    // A nonzero payload distinct from prefill; odd multiplication preserves index uniqueness.
    0x8000_0000 | (key & 0x3fff_ffff)
}

#[inline(never)]
pub fn prepare(lease: &mut Lease<'_>, n: usize, seed: u32, rx: bool) -> Checked<()> {
    dma_error(lease.set_len(SLOT), "whole slot")?;
    let words = lease.as_mut_slice().as_chunks_mut::<4>().0;
    words.fill(GUARD);
    let payload = &mut words[1..=n];
    if rx {
        payload.fill(CANARY.to_le_bytes());
    } else {
        for (i, slot) in payload.iter_mut().enumerate() {
            *slot = word(seed, i).to_le_bytes();
        }
    }
    dma_error(lease.set_range(4, n * 4), "payload range")
}

#[inline(never)]
pub fn verify_memory(lease: &mut Lease<'_>, n: usize, seed: u32, partial: bool) -> Checked<usize> {
    dma_error(lease.set_len(SLOT), "inspect slot")?;
    let slots = lease.as_slice().as_chunks::<4>().0;
    check(
        slots[0] == GUARD && slots[n + 1..].iter().all(|w| *w == GUARD),
        "guard",
    )?;
    let prefix = slots[1..=n]
        .iter()
        .take_while(|w| **w != CANARY.to_le_bytes())
        .count();
    check(partial || prefix == n, "word count")?;
    check(
        slots[1..=prefix]
            .iter()
            .enumerate()
            .all(|(i, w)| *w == word(seed, i).to_le_bytes())
            && slots[prefix + 1..=n]
                .iter()
                .all(|w| *w == CANARY.to_le_bytes()),
        "contents or prefix",
    )?;
    Ok(prefix)
}

#[inline(never)]
pub fn reclaim(transfer: PioTransfer<'_, DmaMode>, expected: Result<(), Error>) -> Checked<()> {
    match transfer.try_reclaim() {
        Ok(result) => check(result == expected, "transfer outcome"),
        Err(_transfer) => Err("transfer still quarantined"),
    }
}

#[inline(never)]
pub fn echo_builder<'program, 'pio>(
    program: &'program InstalledProgram<'pio>,
) -> PIOBuilder<'program, 'pio> {
    PIOBuilder::from_installed_program(program)
        .clock_divisor_fixed_point(200, 0)
        .mov_status(ECHO_STATUS)
}
