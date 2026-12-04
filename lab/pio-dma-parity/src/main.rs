//! Gate D: one-beat PIO DMA and graceful disable, with no pin stimuli.
#![no_std]
#![no_main]
#![cfg_attr(
    any(
        feature = "quarantine",
        feature = "tx-probe",
        feature = "tx-campaign",
        feature = "tx-matrix"
    ),
    allow(dead_code)
)]

#[path = "../../shm-firmware/src/stack_watermark.rs"]
mod stack_watermark;

macro_rules! log {
    ($($arg:tt)*) => { write_log(format_args!($($arg)*)) };
}

#[cfg(any(feature = "tx-campaign", feature = "tx-matrix"))]
mod tx_disconnect;
#[cfg(feature = "tx-matrix")]
mod tx_matrix;
#[cfg(feature = "tx-probe")]
mod tx_probe;

use rp1_hal::{
    clocks::Clocks,
    dma::{Error, Lease, PioFifo, PioTransfer},
    pac::dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE, ch, common, int},
    pio::{
        InstalledProgram, Irq, MovStatus, PIOBuilder, PIOExt, Rx, StateMachine, Stopped, Tx,
        UninitStateMachine,
    },
    timer::{Deadline, Duration, Instant, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();
type PingWord = u32;
type Checked<T> = Result<T, &'static str>;
type Dma<const N: u8> = rp1::DmaChannel<N>;
type FifoIrq = Irq<1, 3>;
type RxDma<const N: u8> = PioFifo<Rx<N, FifoIrq>>;
type Sm<const N: u8> = UninitStateMachine<N, FifoIrq>;

const WORDS: [usize; 5] = [1, 7, 8, 9, 257];
const TRIALS: u32 = 100;
const ABORTS_PER_SM: u32 = 25;
const SLOT: usize = 1040;
const DREQ_EN: u32 = 1 << 31;
const FDEBUG: usize = 0xf000_0008;
const FLEVEL: usize = 0xf000_000c;
const CANARY: u32 = 0;
const GUARD: [u8; 4] = [0x5a; 4];
const PREFILL: u32 = 0xffff_ffff;
const WINDOW: u32 = 1_000;
const COMPLETION: u32 = 10_000;
const PHASE_LIMIT: u32 = 30_000_000;

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let stack = unsafe { stack_watermark::paint_core::<0>() };
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap_or_else(|_| panic!("platform init failed"));
    log!("PIO_D_PLAT ok=1 stack_free={}\n", stack.free_bytes()).unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, Duration::secs(10))
        .unwrap_or_else(|_| panic!("link startup failed"));
    #[cfg(feature = "tx-campaign")]
    tx_disconnect::monitor();
    #[cfg(not(feature = "tx-campaign"))]
    park()
}

#[cfg(not(any(feature = "tx-probe", feature = "tx-campaign", feature = "tx-matrix")))]
#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let stack = unsafe { stack_watermark::paint() };
    let clocks = Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
    let (pio, sms) = p.pio.split_wait(&clocks).unwrap();
    let mut dma = p
        .dma
        .init(&clocks)
        .unwrap_or_else(|_| panic!("DMA init failed"));
    let pool = p.dma_pool;
    let wait = &mut { p.wait_timer };
    let mut lease = pool.lease(0, SLOT).unwrap();
    // Check TX occupancy before PULL so the idle loop stays clear of TXSTALL. Every builder of
    // this program selects ECHO_STATUS: Y is all ones while TX is empty.
    let echo = rp1_hal::pio::pio_asm!(
        ".wrap_target",
        "again:",
        "mov y, status",
        "jmp !y receive",
        "jmp again",
        "receive:",
        "pull noblock",
        "mov isr, osr",
        "push noblock",
        "nop [7]",
        ".wrap",
    );
    let program = pio.install(&echo.program).unwrap();
    #[cfg(not(feature = "quarantine"))]
    log!("PIO_D_INIT clocks=1 pio=1 dma=1 echo=1\n").unwrap();
    let mut ping = p
        .link
        .open()
        .unwrap_or_else(|_| panic!("link attachment failed"))
        .ping;
    #[cfg(feature = "quarantine")]
    {
        log!(
            "PIO_D_QUARANTINE_READY core=1 clk_hz={}\n",
            clocks.sys().raw()
        )
        .unwrap();
        wait_for_trigger(&mut ping);
        let result = quarantine(sms.sm3, &program, &mut dma.ch7, &pool, lease, wait);
        log!(
            "PIO_D_QUARANTINE_END pass={} error={}\n",
            u8::from(result.is_ok()),
            result.err().unwrap_or("None")
        )
        .unwrap();
    }
    #[cfg(not(feature = "quarantine"))]
    {
        let mut tokens = (sms.sm0, sms.sm1, sms.sm2, sms.sm3);
        log!(
            "PIO_D_READY core=1 clk_hz={} divider=200:0 quantization_us=1 irq40=masked\n",
            clocks.sys().raw()
        )
        .unwrap();
        for run in 1..=2 {
            wait_for_trigger(&mut ping);
            let start = tick();
            let result = (|| {
                let (a, b, c, d) = tokens;
                let a = run_sm(a, &program, run, &mut dma.ch0, &mut lease, wait)?;
                let b = run_sm(b, &program, run, &mut dma.ch0, &mut lease, wait)?;
                let c = run_sm(c, &program, run, &mut dma.ch0, &mut lease, wait)?;
                let d = run_sm(d, &program, run, &mut dma.ch0, &mut lease, wait)?;
                Ok::<_, &'static str>((a, b, c, d))
            })();
            let end = tick();
            let pass = result.is_ok() && elapsed(start, end) < PHASE_LIMIT;
            log!(
                "PIO_D_END run={run} pass={} start={start} end={end} stack_free={} error={}\n",
                u8::from(pass),
                stack.free_bytes(),
                result.as_ref().err().copied().unwrap_or("None")
            )
            .unwrap();
            if !pass {
                park();
            }
            tokens = result.unwrap_or_else(|_| park());
        }
    }
    park()
}

#[cfg(feature = "tx-probe")]
#[entry(proc1)]
fn main_probe(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
    let _pio = p.pio.split_wait(&clocks).unwrap();
    let _dma = p.dma.init(&clocks).unwrap();
    let mut lease = p.dma_pool.lease(0, SLOT).unwrap();
    let mut ping = p
        .link
        .open()
        .unwrap_or_else(|_| panic!("link attachment failed"))
        .ping;
    log!("PIO_TX_PROBE_READY\n").unwrap();
    wait_for_trigger(&mut ping);
    tx_probe::run(&mut lease);
    park()
}

#[cfg(any(feature = "tx-campaign", feature = "tx-matrix"))]
#[entry(proc1)]
fn main_tx(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
    let (pio, sms) = p.pio.split_wait(&clocks).unwrap();
    let mut dma = p
        .dma
        .init(&clocks)
        .unwrap_or_else(|_| panic!("DMA init failed"));
    let mut lease = p.dma_pool.lease(0, SLOT).unwrap();
    let mut wait = p.wait_timer;
    let mut ping = p
        .link
        .open()
        .unwrap_or_else(|_| panic!("link attachment failed"))
        .ping;
    let mut fixture = tx_disconnect::Fixture::new(p.pins.gpio12, p.pins.gpio22);
    let mut tokens = (sms.sm0, sms.sm1, sms.sm2, sms.sm3);
    log!("PIO_TX_READY\n").unwrap();
    for run in 1..=2 {
        wait_for_trigger(&mut ping);
        let start = tick();
        #[cfg(feature = "tx-campaign")]
        let result = (|| {
            let (a, b, c, d) = tokens;
            let a = fixture.run(a, &pio, &mut dma.ch0, &mut lease, &mut wait, run)?;
            let a =
                fixture.restart_after_cancel(a, &pio, &mut dma.ch0, &mut lease, &mut wait, run)?;
            Ok::<_, &'static str>((a, b, c, d))
        })();
        #[cfg(feature = "tx-matrix")]
        let result = tx_matrix::run(
            tokens,
            &mut fixture,
            &pio,
            tx_matrix::Channels {
                deep: &mut dma.ch0,
                shallow: &mut dma.ch7,
                sequence: 0,
            },
            &mut lease,
            &mut wait,
            run,
        );
        let end = tick();
        log!(
            "PIO_TX_END run={run} pass={} start={start} end={end} error={}\n",
            u8::from(result.is_ok() && elapsed(start, end) < PHASE_LIMIT),
            result.as_ref().err().copied().unwrap_or("None"),
        )
        .unwrap();
        tokens = result.unwrap_or_else(|_| park());
    }
    park()
}

fn wait_for_trigger(ping: &mut rp1::link::Ping) {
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

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

fn read(address: usize) -> u32 {
    // This probe owns the selected PIO and DMA registers on proc1.
    unsafe { (address as *const u32).read_volatile() }
}

fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}

fn dma_reg<const C: u8>(offset: usize) -> usize {
    BASE + CHANNEL_BASE + usize::from(C) * CHANNEL_STRIDE + offset
}

fn ctrl(sm: u8, rx: bool) -> usize {
    0xf000_00e4 + usize::from(sm) * 0x20 + usize::from(rx) * 4
}

/// The STATUS comparator of the echo programs: `jmp !y receive` runs once TX holds a word.
const ECHO_STATUS: MovStatus = MovStatus::TxLessThan(1);

fn level(sm: u8, rx: bool) -> u32 {
    (read(FLEVEL) >> (sm * 8 + u8::from(rx) * 4)) & 15
}

fn tick() -> u32 {
    Timer::new().now_32().ticks()
}

fn elapsed(start: u32, end: u32) -> u32 {
    end.wrapping_sub(start)
}

fn deadline(us: u32) -> Deadline {
    Deadline::at(Instant::from_ticks(
        Timer::new().now().ticks() + u64::from(us),
    ))
}

fn check(condition: bool, stage: &'static str) -> Checked<()> {
    condition.then_some(()).ok_or(stage)
}

fn dma_error<T>(result: Result<T, Error>, stage: &'static str) -> Checked<T> {
    result.map_err(|error| log_dma_error(error, stage))
}

#[cold]
#[inline(never)]
fn log_dma_error(error: Error, stage: &'static str) -> &'static str {
    let _ = log!("PIO_D_DMA_ERROR stage={stage} error={error:?}\n");
    stage
}

fn until(mut probe: impl FnMut() -> bool, us: u32) -> Checked<()> {
    let start = tick();
    while !probe() {
        check(elapsed(start, tick()) < us, "fifo deadline")?;
    }
    Ok(())
}

fn seed<const SM: u8>(run: u32, trial: u32, n: usize, rx: bool) -> u32 {
    (run << 24) | (u32::from(SM) << 22) | (u32::from(rx) << 21) | ((n as u32) << 8) | trial
}

#[inline]
fn word(seed: u32, index: usize) -> u32 {
    let key = seed.rotate_left(13) ^ (index as u32).wrapping_mul(0x9e37_79b9);
    // A nonzero payload distinct from prefill; odd multiplication preserves index uniqueness.
    0x8000_0000 | (key & 0x3fff_ffff)
}

#[inline(never)]
fn prepare(lease: &mut Lease<'_>, n: usize, seed: u32, rx: bool) -> Checked<()> {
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
fn verify_memory(lease: &mut Lease<'_>, n: usize, seed: u32, partial: bool) -> Checked<usize> {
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
fn reclaim(transfer: PioTransfer<'_, rp1::DmaMode>, expected: Result<(), Error>) -> Checked<()> {
    match transfer.try_reclaim() {
        Ok(result) => check(result == expected, "transfer outcome"),
        Err(_transfer) => Err("transfer still quarantined"),
    }
}

// Measure strictly more than a thousand timer ticks, including quantisation.
#[inline(never)]
fn no_progress(sm: u8) -> Checked<Sample> {
    let progress = read(dma_reg::<0>(ch::STATUS));
    let mask = 0xff << (sm * 8);
    let fifo = read(FLEVEL) & mask;
    let start = tick();
    Timer::new()
        .delay_polling(Duration::micros(WINDOW + 1))
        .map_err(|_| "off timer")?;
    let stop = tick();
    check(elapsed(start, stop) > WINDOW, "off time")?;
    check(
        read(dma_reg::<0>(ch::STATUS)) == progress
            && read(FLEVEL) & mask == fifo
            && read(BASE + common::CHEN) & 1 != 0
            && read(dma_reg::<0>(ch::INTSTATUS)) & (int::DMA_TFR_DONE | int::ALL_ERR) == 0,
        "off progress",
    )?;
    Ok(Sample { start, stop })
}

#[derive(Clone, Copy)]
struct Sample {
    start: u32,
    stop: u32,
}
impl Sample {
    fn upper(self) -> u32 {
        elapsed(self.start, self.stop) + 1
    }

    fn lower(self) -> u32 {
        self.upper().saturating_sub(2)
    }
}

#[derive(Clone, Copy)]
struct Range {
    min: Sample,
    max: Sample,
}

impl Range {
    fn new() -> Self {
        Self {
            min: Sample {
                start: 0,
                stop: PHASE_LIMIT,
            },
            max: Sample { start: 0, stop: 0 },
        }
    }

    fn add(&mut self, sample: Sample) {
        if sample.lower() < self.min.lower() {
            self.min = sample;
        }
        if sample.upper() >= self.max.upper() {
            self.max = sample;
        }
    }
}

type Machine<'a, 'b, const SM: u8> = StateMachine<'a, 'b, SM, Stopped>;

trait CpuFifo {
    fn write(&mut self, _word: u32) -> bool {
        false
    }
    fn read(&mut self) -> Option<u32> {
        None
    }
}
impl<const SM: u8> CpuFifo for Tx<SM, FifoIrq> {
    fn write(&mut self, word: u32) -> bool {
        self.write(word)
    }
}
impl<const SM: u8> CpuFifo for Rx<SM, FifoIrq> {
    fn read(&mut self) -> Option<u32> {
        self.read()
    }
}

struct Trial {
    done: Sample,
    blocked: Sample,
    masked: Sample,
}
#[inline(never)]
fn trial<'a, 'b, const SM: u8>(
    sm: Machine<'a, 'b, SM>,
    mut tx: Tx<SM, FifoIrq>,
    rx: &mut RxDma<SM>,
    dma: &mut Dma<0>,
    lease: &mut Lease<'_>,
    n: usize,
    seed: u32,
    inbound: bool,
) -> Checked<(Machine<'a, 'b, SM>, Tx<SM, FifoIrq>, Trial)> {
    prepare(lease, n, seed, inbound)?;
    let address = ctrl(SM, inbound);
    let (sm, tx, blocked, (done, masked)) = if inbound {
        check(level(SM, true) == 0, "blocked RX FIFO")?;
        let transfer = dma_error(dma.try_start_from_pio(rx, lease), "start rx")?;
        let (config, blocked) = mask_after_blocked(SM, address, 1)?;
        let running = sm.start().map_err(|_| "RX SM start")?;
        let samples = exchange(transfer, &mut tx, SM, inbound, n, seed, address, config)?;
        (running.stop(), tx, blocked, samples)
    } else {
        for _ in 0..8 {
            check(tx.write(PREFILL), "TX prefill")?;
        }
        check(level(SM, false) == 8, "blocked TX FIFO")?;
        let mut tx = tx.into_dma(sm);
        let mut transfer = dma_error(dma.try_start_to_pio(lease, &mut tx), "start tx")?;
        let (config, blocked) = mask_after_blocked(SM, address, 7)?;
        transfer.start().map_err(|_| "TX SM start")?;
        let samples = exchange(
            transfer,
            rx.try_cpu().ok_or("RX held")?,
            SM,
            inbound,
            n,
            seed,
            address,
            config,
        )?;
        let (sm, tx) = tx.try_into_inner().map_err(|_| "TX held")?;
        (sm, tx, blocked, samples)
    };
    verify_memory(lease, n, seed, false)?;
    Ok((
        sm,
        tx,
        Trial {
            done,
            blocked,
            masked,
        },
    ))
}

fn mask_after_blocked(sm: u8, address: usize, threshold: u32) -> Checked<(u32, Sample)> {
    let config = read(address);
    check(
        config & (DREQ_EN | 31) == DREQ_EN | threshold,
        "DREQ enable/threshold",
    )?;
    let blocked = no_progress(sm)?;
    write(address, config & 31);
    check(read(address) & DREQ_EN == 0, "DREQ mask injection")?;
    Ok((config, blocked))
}

#[inline(never)]
fn exchange(
    mut transfer: PioTransfer<'_, rp1::DmaMode>,
    cpu: &mut dyn CpuFifo,
    sm: u8,
    inbound: bool,
    n: usize,
    seed: u32,
    address: usize,
    config: u32,
) -> Checked<(Sample, Sample)> {
    if inbound {
        check(cpu.write(word(seed, 0)), "RX prime")?;
        until(|| level(sm, true) == 1, WINDOW)?;
    } else {
        let mut drained = 0;
        until(
            || {
                if let Some(value) = cpu.read() {
                    if value != PREFILL {
                        return true;
                    }
                    drained += 1;
                }
                drained == 8
            },
            WINDOW,
        )?;
        check(
            drained == 8 && level(sm, false) == 0,
            "TX prefill count/content",
        )?;
    }
    let masked = no_progress(sm)?;

    let end = deadline(COMPLETION - 1);
    let start = tick();
    write(address, config & (DREQ_EN | 31));
    if inbound {
        let mut sent = 1;
        until(
            || {
                if sent < n && cpu.write(word(seed, sent)) {
                    sent += 1;
                }
                sent == n
            },
            COMPLETION - 1,
        )?;
    } else {
        let mut received = 0;
        until(
            || {
                if let Some(value) = cpu.read() {
                    if value != word(seed, received) {
                        return true;
                    }
                    received += 1;
                }
                received == n
            },
            COMPLETION - 1,
        )?;
        check(received == n, "TX contents or count")?;
    }
    dma_error(transfer.wait_polling(end), "wait complete")?;
    let done = Sample {
        start,
        stop: tick(),
    };
    check(done.upper() <= COMPLETION, "completion time")?;
    check(
        transfer.terminal_status() & int::DMA_TFR_DONE != 0,
        "completion proof",
    )?;
    reclaim(transfer, Ok(()))?;
    check(read(address) & DREQ_EN == 0, "DREQ retired")?;
    check(
        level(sm, false) == 0 && level(sm, true) == 0,
        "surplus FIFO data",
    )?;
    Timer::new()
        .delay_polling(Duration::micros(40))
        .map_err(|_| "extra guard timer")?;
    check(
        level(sm, false) == 0 && level(sm, true) == 0,
        "late FIFO data",
    )?;
    check(read(FDEBUG) & (0x0101_0101 << sm) == 0, "FDEBUG")?;
    Ok((done, masked))
}

#[inline(never)]
fn echo_builder<'program, 'pio>(
    program: &'program InstalledProgram<'pio>,
) -> PIOBuilder<'program, 'pio> {
    PIOBuilder::from_installed_program(program)
        .clock_divisor_fixed_point(200, 0)
        .mov_status(ECHO_STATUS)
}

#[inline(never)]
fn run_sm<const SM: u8>(
    token: Sm<SM>,
    program: &InstalledProgram<'_>,
    run: u32,
    dma: &mut Dma<0>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
) -> Checked<Sm<SM>> {
    let (mut sm, rx, mut tx) = echo_builder(program).build(token).map_err(|_| "SM build")?;
    let mut rx = rx.into_dma();
    for inbound in [false, true] {
        for n in WORDS {
            let mut timings = [Range::new(); 3];
            for i in 0..TRIALS {
                let result = trial(
                    sm,
                    tx,
                    &mut rx,
                    dma,
                    lease,
                    n,
                    seed::<SM>(run, i, n, inbound),
                    inbound,
                );
                let (next, next_tx, sample) =
                    result.map_err(|stage| trial_fail(run, SM, inbound, n, i, stage))?;
                sm = next;
                tx = next_tx;
                for (range, observation) in
                    timings
                        .iter_mut()
                        .zip([sample.done, sample.blocked, sample.masked])
                {
                    range.add(observation);
                }
            }
            log_fifo(run, SM, inbound, n, timings);
        }
    }
    let mut min = usize::MAX;
    let (mut max, mut partials) = (0, 0);
    let mut stops = Range::new();
    for i in 0..ABORTS_PER_SM {
        let (next, prefix, stop) = abort(
            sm,
            &mut rx,
            &mut tx,
            dma,
            lease,
            wait,
            seed::<SM>(run, i, 257, true),
            i,
        )?;
        sm = next;
        min = min.min(prefix);
        max = max.max(prefix);
        stops.add(stop);
        partials += u32::from((1..257).contains(&prefix));
    }
    log_abort(run, SM, min, max, stops, partials);
    let (token, _) = sm.uninit(rx.try_into_inner().ok().unwrap(), tx);
    Ok(token)
}

#[cold]
#[inline(never)]
fn trial_fail(
    run: u32,
    sm: u8,
    inbound: bool,
    n: usize,
    i: u32,
    stage: &'static str,
) -> &'static str {
    let _ = log!(
        "PIO_D_TRIAL_FAIL run={run} sm={sm} rx={} n={n} i={i} stage={stage} tx={} rxf={} fdebug={:#x} progress={:#x} status={:#x} control={:#x}\n",
        u8::from(inbound),
        level(sm, false),
        level(sm, true),
        read(FDEBUG),
        read(dma_reg::<0>(ch::STATUS)),
        read(dma_reg::<0>(ch::INTSTATUS)),
        read(ctrl(sm, inbound))
    );
    stage
}

#[inline(never)]
fn log_fifo(run: u32, sm: u8, inbound: bool, n: usize, [done, blocked, masked]: [Range; 3]) {
    log!("PIO_D_FIFO run={run} sm={sm} rx={} words={n} count={TRIALS} total_words={} blocked_min={} blocked_max={} b_start={} b_stop={} b_max_start={} b_max_stop={} masked_min={} masked_max={} m_start={} m_stop={} m_max_start={} m_max_stop={} min={} max={} min_start={} min_stop={} start={} stop={} progress=0 content=0 guard=0 fdebug=0\n",
        u8::from(inbound), n * TRIALS as usize,
        blocked.min.lower(), blocked.max.upper(), blocked.min.start, blocked.min.stop,
        blocked.max.start, blocked.max.stop,
        masked.min.lower(), masked.max.upper(), masked.min.start, masked.min.stop,
        masked.max.start, masked.max.stop,
        done.min.lower(), done.max.upper(), done.min.start, done.min.stop,
        done.max.start, done.max.stop).unwrap();
}

#[inline(never)]
fn log_abort(run: u32, sm: u8, min: usize, max: usize, stops: Range, partials: u32) {
    log!("PIO_D_ABORT run={run} sm={sm} count={ABORTS_PER_SM} words=257 min={min} max={max} partials={partials} min_us={} max_us={} min_start={} min_stop={} start={} stop={} reuse={ABORTS_PER_SM} guard=0 fdebug=0\n",
        stops.min.lower(), stops.max.upper(), stops.min.start, stops.min.stop,
        stops.max.start, stops.max.stop).unwrap();
}

#[inline(never)]
fn abort<'a, 'b, const SM: u8>(
    sm: Machine<'a, 'b, SM>,
    rx: &mut RxDma<SM>,
    tx: &mut Tx<SM, FifoIrq>,
    dma: &mut Dma<0>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    seed: u32,
    trial: u32,
) -> Checked<(Machine<'a, 'b, SM>, usize, Sample)> {
    prepare(lease, 257, seed, true)?;
    let running = sm.start().map_err(|_| "abort SM start")?;
    let transfer = dma_error(dma.try_start_from_pio(rx, lease), "abort start")?;
    let stop = cancel_probe(transfer, tx, SM, wait, seed, trial)?;
    check(read(ctrl(SM, true)) & DREQ_EN == 0, "abort DREQ retired")?;
    let prefix = verify_memory(lease, 257, seed, true)?;
    // Give pending FIFO work an opportunity to surface before checking the stopped buffer again.
    Timer::new()
        .delay_polling(Duration::micros(100))
        .map_err(|_| "abort guard timer")?;
    check(
        verify_memory(lease, 257, seed, true)? == prefix,
        "late writes after abort",
    )?;
    check(read(FDEBUG) & (0x0101_0101 << SM) == 0, "abort FDEBUG")?;
    let mut sm = running.stop();
    sm.clear_fifos(rx.try_cpu().ok_or("abort RX held")?, tx);
    sm.restart();
    // Confirmed retirements admit a fresh transfer, including the final cancellation.
    prepare(lease, 1, seed, true)?;
    let running = sm.start().map_err(|_| "reuse SM start")?;
    let transfer = dma_error(dma.try_start_from_pio(rx, lease), "reused channel start")?;
    complete_reuse(transfer, tx, seed)?;
    verify_memory(lease, 1, seed, false)?;
    Ok((running.stop(), prefix, stop))
}

#[inline(never)]
fn complete_reuse(
    mut transfer: PioTransfer<'_, rp1::DmaMode>,
    tx: &mut dyn CpuFifo,
    seed: u32,
) -> Checked<()> {
    check(tx.write(word(seed, 0)), "reuse write")?;
    dma_error(
        transfer.wait_polling(deadline(COMPLETION)),
        "reused channel completion",
    )?;
    reclaim(transfer, Ok(()))
}

#[inline(never)]
fn cancel_probe(
    mut transfer: PioTransfer<'_, rp1::DmaMode>,
    tx: &mut dyn CpuFifo,
    sm: u8,
    wait: &mut WaitTimer,
    seed: u32,
    trial: u32,
) -> Checked<Sample> {
    let mut sent = 0;
    let stimulus = (trial * 7 % 23) as usize;
    until(
        || {
            if sent < stimulus && tx.write(word(seed, sent)) {
                sent += 1;
            }
            sent == stimulus
        },
        WINDOW,
    )?;
    until(|| level(sm, false) <= 4, WINDOW)?;
    let end = deadline(900);
    let start = tick();
    dma_error(transfer.cancel_until(wait, end), "abort stop")?;
    let sample = Sample {
        start,
        stop: tick(),
    };
    check(
        sample.upper() <= WINDOW && (transfer.terminal_status() & int::CH_DISABLED != 0),
        "abort proof",
    )?;
    reclaim(transfer, Err(Error::Cancelled))?;
    Ok(sample)
}

fn quarantine<const SM: u8>(
    token: Sm<SM>,
    program: &InstalledProgram<'_>,
    dma: &mut Dma<7>,
    pool: &rp1_hal::dma::Pool<1>,
    mut lease: Lease<'_>,
    wait: &mut WaitTimer,
) -> Checked<()> {
    let (sm, _rx, mut tx) = echo_builder(program)
        .build(token)
        .map_err(|_| "quarantine SM build")?;
    // Keep an owned destination and lease through an abort with outstanding payload.
    for _ in 0..8 {
        check(tx.write(PREFILL), "quarantine prefill")?;
    }
    check(level(SM, false) == 8, "quarantine FIFO full")?;
    let mut tx = tx.into_dma(sm);
    prepare(&mut lease, 257, seed::<SM>(0, 0, 257, false), false)?;
    let mut transfer = dma_error(
        dma.try_start_to_pio(&mut lease, &mut tx),
        "quarantine start",
    )?;
    Timer::new()
        .delay_polling(Duration::micros(WINDOW + 1))
        .map_err(|_| "quarantine prefetch timer")?;
    let active = read(BASE + common::CHEN) & (1 << 7) != 0;
    write(ctrl(SM, false), 0);
    write(BASE + common::CHEN_H, (1 << 7) | (1 << 15));
    until(
        || read(dma_reg::<7>(ch::INTSTATUS)) & int::CH_ABORTED != 0,
        WINDOW,
    )?;
    let end = deadline(900);
    let start = tick();
    let decision = transfer.cancel_until(wait, end);
    let stop = tick();
    until(|| elapsed(start, tick()) > WINDOW, WINDOW + 2)?;
    let observed = tick();
    let transfer = match transfer.try_reclaim() {
        Err(transfer) => transfer,
        Ok(_) => return Err("reclaimed without proof"),
    };
    drop(transfer);
    let disabled = read(BASE + common::CHEN) & (1 << 7) == 0;
    let masked = read(ctrl(SM, false)) & DREQ_EN == 0;
    let terminal = read(dma_reg::<7>(ch::INTSTATUS));
    let fifo = level(SM, false);
    let fdebug = read(FDEBUG) & (0x0101_0101 << SM);
    let quarantined = tx.is_quarantined()
        && tx.try_cpu().is_none()
        && lease.is_quarantined()
        && lease.as_mut_slice().is_empty();
    let channel_held = dma.is_quarantined();
    let retry = dma.try_recover();
    drop(lease);
    let claimed = matches!(pool.lease(0, 36), Err(Error::Busy));
    let fifo_held = tx.try_into_inner().is_err();
    log!("PIO_D_QUARANTINE sm={SM} active={} disabled={} masked={} terminal={terminal} start={start} stop={stop} observed={observed} level={fifo} fdebug={fdebug} decision={decision:?} retry={retry:?} held={} claimed={} fifo={}\n",
        u8::from(active), u8::from(disabled), u8::from(masked), u8::from(quarantined), u8::from(claimed), u8::from(fifo_held)).unwrap();
    check(
        active
            && disabled
            && masked
            && terminal == int::CH_ABORTED
            && fifo == 8
            && fdebug == 0
            && elapsed(start, stop) + 1 <= WINDOW
            && matches!(decision, Err(Error::Quarantined(bits)) if bits & int::CH_ABORTED != 0)
            && retry == Err(Error::Recovering)
            && quarantined
            && channel_held
            && claimed
            && fifo_held,
        "quarantine proof",
    )
}

// Proc0 logs before launch, then proc1 is the sole UART0 writer.
const UART: usize = 0x4003_0000;

struct Uart(Option<u32>);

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

fn write_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    core::fmt::write(&mut Uart(None), args)
}
