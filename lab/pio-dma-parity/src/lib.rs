//! Shared parts of the PIO DMA images in `src/bin`: register helpers, the payload pattern and
//! its checks, the trigger, and the checksummed UART0 log.
#![no_std]

#[path = "../../shm-firmware/src/stack_watermark.rs"]
pub mod stack_watermark;

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::write_log(format_args!($($arg)*)) };
}

pub mod tx_disconnect;

use rp1_hal::{
    dma::{Error, Lease, PioFifo, PioTransfer},
    pac::dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE},
    pio::{InstalledProgram, Irq, MovStatus, PIOBuilder, Rx, UninitStateMachine},
    timer::{Deadline, Instant, Timer},
};

pub type Checked<T> = Result<T, &'static str>;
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
pub const FDEBUG: usize = 0xf000_0008;
pub const FLEVEL: usize = 0xf000_000c;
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

pub fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

pub fn read(address: usize) -> u32 {
    // This probe owns the selected PIO and DMA registers on proc1.
    unsafe { (address as *const u32).read_volatile() }
}

pub fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}

pub fn dma_reg<const C: u8>(offset: usize) -> usize {
    BASE + CHANNEL_BASE + usize::from(C) * CHANNEL_STRIDE + offset
}

pub fn ctrl(sm: u8, rx: bool) -> usize {
    0xf000_00e4 + usize::from(sm) * 0x20 + usize::from(rx) * 4
}

/// The STATUS comparator of the echo programs: `jmp !y receive` runs once TX holds a word.
pub const ECHO_STATUS: MovStatus = MovStatus::TxLessThan(1);

pub fn level(sm: u8, rx: bool) -> u32 {
    (read(FLEVEL) >> (sm * 8 + u8::from(rx) * 4)) & 15
}

pub fn tick() -> u32 {
    Timer::new().now_32().ticks()
}

pub fn elapsed(start: u32, end: u32) -> u32 {
    end.wrapping_sub(start)
}

pub fn deadline(us: u32) -> Deadline {
    Deadline::at(Instant::from_ticks(
        Timer::new().now().ticks() + u64::from(us),
    ))
}

pub fn check(condition: bool, stage: &'static str) -> Checked<()> {
    condition.then_some(()).ok_or(stage)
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

pub fn until(mut probe: impl FnMut() -> bool, us: u32) -> Checked<()> {
    let start = tick();
    while !probe() {
        check(elapsed(start, tick()) < us, "fifo deadline")?;
    }
    Ok(())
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

// Proc0 logs before launch, then proc1 is the sole UART0 writer.
pub const UART: usize = 0x4003_0000;

pub struct Uart(pub Option<u32>);

impl core::fmt::Write for Uart {
    #[inline(never)]
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            until(|| read(UART + 0x18) & (1 << 5) == 0, 10_000).map_err(|_| core::fmt::Error)?;
            write(UART, u32::from(byte));
            if let Some(sum) = &mut self.0 {
                *sum = (*sum ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            }
        }
        Ok(())
    }
}

pub fn write_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    core::fmt::write(&mut Uart(None), args)
}
