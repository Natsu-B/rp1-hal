//! Gate D transfer image: one-beat PIO DMA in both directions on all four state machines,
//! with DREQ masking, completion timing and graceful cancellation. No pin stimuli.
#![no_std]
#![no_main]

use pio_dma_parity::*;
use rp1_hal::{
    clocks::Clocks,
    dma::{Error, Lease, PioTransfer},
    pac::dw_axi_dmac::{BASE, ch, common, int},
    pio::{InstalledProgram, PIOExt, Rx, StateMachine, Stopped, Tx},
    timer::{Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();
include!("../../../ping-word.rs");

const TRIALS: u32 = 100;
const ABORTS_PER_SM: u32 = 25;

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
    park()
}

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
    log!("PIO_D_INIT\n").unwrap();
    let mut ping = p
        .link
        .open()
        .unwrap_or_else(|_| panic!("link attachment failed"))
        .ping;
    let mut tokens = (sms.sm0, sms.sm1, sms.sm2, sms.sm3);
    log!("PIO_D_READY clk_hz={}\n", clocks.sys().raw()).unwrap();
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
    park()
}

// Measure strictly more than a thousand timer ticks, including quantisation.
#[inline(never)]
fn no_progress(sm: u8) -> Checked<Sample> {
    let progress = read(dma_reg::<0>(ch::STATUS));
    let mask = 0xff << (sm * 8);
    let fifo = read(regs::pio_flevel()) & mask;
    let start = tick();
    Timer::new()
        .delay_polling(Duration::micros(WINDOW + 1))
        .map_err(|_| "off timer")?;
    let stop = tick();
    check(elapsed(start, stop) > WINDOW, "off time")?;
    check(
        read(dma_reg::<0>(ch::STATUS)) == progress
            && read(regs::pio_flevel()) & mask == fifo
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
    let address = regs::pio_dreq_ctrl(SM, inbound);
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
        transfer.start_sm().map_err(|_| "TX SM start")?;
        let samples = exchange(
            transfer.into(),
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
    dma_error(transfer.polling().wait_until(end), "wait complete")?;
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
    check(
        read(regs::pio_fdebug()) & (0x0101_0101 << sm) == 0,
        "FDEBUG",
    )?;
    Ok((done, masked))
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
            let mut count = 0;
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
                count += 1;
            }
            log_fifo(run, SM, inbound, n, count, timings);
        }
    }
    let mut min = usize::MAX;
    let (mut max, mut partials) = (0, 0);
    let mut stops = Range::new();
    let mut count = 0;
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
        count += 1;
    }
    log_abort(run, SM, count, min, max, stops, partials);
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
        read(regs::pio_fdebug()),
        read(dma_reg::<0>(ch::STATUS)),
        read(dma_reg::<0>(ch::INTSTATUS)),
        read(regs::pio_dreq_ctrl(sm, inbound))
    );
    stage
}

#[inline(never)]
fn log_fifo(
    run: u32,
    sm: u8,
    inbound: bool,
    n: usize,
    count: u32,
    [done, blocked, masked]: [Range; 3],
) {
    log!("PIO_D_FIFO run={run} sm={sm} rx={} words={n} count={count} blocked_min={} blocked_max={} b_start={} b_stop={} b_max_start={} b_max_stop={} masked_min={} masked_max={} m_start={} m_stop={} m_max_start={} m_max_stop={} min={} max={} min_start={} min_stop={} start={} stop={}\n",
        u8::from(inbound),
        blocked.min.lower(), blocked.max.upper(), blocked.min.start, blocked.min.stop,
        blocked.max.start, blocked.max.stop,
        masked.min.lower(), masked.max.upper(), masked.min.start, masked.min.stop,
        masked.max.start, masked.max.stop,
        done.min.lower(), done.max.upper(), done.min.start, done.min.stop,
        done.max.start, done.max.stop).unwrap();
}

#[inline(never)]
fn log_abort(run: u32, sm: u8, count: u32, min: usize, max: usize, stops: Range, partials: u32) {
    log!("PIO_D_ABORT run={run} sm={sm} count={count} min={min} max={max} partials={partials} min_us={} max_us={} min_start={} min_stop={} start={} stop={}\n",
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
    check(
        read(regs::pio_dreq_ctrl(SM, true)) & DREQ_EN == 0,
        "abort DREQ retired",
    )?;
    let prefix = verify_memory(lease, 257, seed, true)?;
    // Give pending FIFO work an opportunity to surface before checking the stopped buffer again.
    Timer::new()
        .delay_polling(Duration::micros(100))
        .map_err(|_| "abort guard timer")?;
    check(
        verify_memory(lease, 257, seed, true)? == prefix,
        "late writes after abort",
    )?;
    check(
        read(regs::pio_fdebug()) & (0x0101_0101 << SM) == 0,
        "abort FDEBUG",
    )?;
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
        transfer.polling().wait_until(deadline(COMPLETION)),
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
    dma_error(transfer.blocking(wait).cancel_until(end), "abort stop")?;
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
