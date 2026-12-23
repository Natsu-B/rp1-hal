//! PIO TX matrix image: cancellation and channel reuse across transfer sizes and FIFO layouts
//! on two DMA channels. The pad stays isolated; each trial reads the delivered words back
//! through the PIO output latch (PADOUT). Proc0 parks.
#![no_std]
#![no_main]

use core::fmt;
use pio_dma_parity::{tx_disconnect::Fixture, *};
use rp1_hal::{
    clocks::Clocks,
    dma::{Error, Lease, PioTxTransfer},
    gpio::PadConfig,
    pac::dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE, ch, common, int},
    pio::{
        Buffers, InitialOutput, InstalledProgram, PIO, PIOBuilder, PIOExt, Pins, PioPin,
        StateMachine, Stopped, Tx, pio_asm,
    },
    timer::{Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();
include!("../../../ping-word.rs");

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
        let result = run_matrix(
            tokens,
            &mut fixture,
            &pio,
            Channels {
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

type Tokens = (Sm<0>, Sm<1>, Sm<2>, Sm<3>);
const TRIALS_PER_SIZE: u32 = 10;
const TRIALS_PER_LAYOUT: u32 = 50;
const PADOUT: usize = 0xf000_0040;
const QUIET_US: u32 = 100;

struct Channels<'a> {
    pub deep: &'a mut Dma<0>,
    pub shallow: &'a mut Dma<7>,
    pub sequence: u32,
}

impl Channels<'_> {
    #[inline(never)]
    fn start<'t, const SM: u8>(
        &'t mut self,
        full: bool,
        lease: &'t mut Lease<'_>,
        endpoint: &'t mut rp1_hal::dma::PioTx<'_, '_, SM, FifoIrq>,
    ) -> Result<PioTxTransfer<'t, rp1::DmaMode>, Error> {
        if full {
            self.deep.try_start_to_pio(lease, endpoint)
        } else {
            self.shallow.try_start_to_pio(lease, endpoint)
        }
    }
}

fn run_matrix(
    (a, b, c, d): Tokens,
    fixture: &mut Fixture,
    pio: &PIO,
    mut dma: Channels<'_>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Tokens> {
    let idle = pio_asm!(".wrap_target", "nop", ".wrap");
    let program = pio.install(&idle.program).map_err(|_| "TX probe program")?;
    let tokens = (
        run_sm(a, &mut fixture.output, &program, &mut dma, lease, wait, run)?,
        run_sm(b, &mut fixture.output, &program, &mut dma, lease, wait, run)?,
        run_sm(c, &mut fixture.output, &program, &mut dma, lease, wait, run)?,
        run_sm(d, &mut fixture.output, &program, &mut dma, lease, wait, run)?,
    );
    program.uninstall().map_err(|_| "TX probe uninstall")?;
    Ok(tokens)
}

#[inline(never)]
fn run_sm<const SM: u8>(
    mut token: Sm<SM>,
    output: &mut Option<PioPin<12>>,
    program: &InstalledProgram<'_>,
    dma: &mut Channels<'_>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Sm<SM>> {
    for (layout, full) in [
        (Buffers::OnlyTx, false),
        (Buffers::RxTx, true),
        (Buffers::OnlyTx, true),
    ] {
        token = run_layout(token, output, program, dma, lease, wait, run, layout, full)?;
    }
    Ok(token)
}

#[inline(never)]
fn probe_builder<'program, 'pio>(
    program: &'program InstalledProgram<'pio>,
    pin: PioPin<12>,
    layout: Buffers,
) -> PIOBuilder<'program, 'pio> {
    PIOBuilder::from_installed_program(program)
        .out_pins(12, 1)
        .pins(Pins::new().output(pin, PadConfig::OUTPUT_DEFAULT, InitialOutput::HiZLow))
        .buffers(layout)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_layout<const SM: u8>(
    token: Sm<SM>,
    output: &mut Option<PioPin<12>>,
    program: &InstalledProgram<'_>,
    dma: &mut Channels<'_>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
    layout: Buffers,
    full: bool,
) -> Checked<Sm<SM>> {
    let pin = output.take().ok_or("TX probe pin held")?;
    let (mut sm, rx, mut tx) = probe_builder(program, pin, layout)
        .build(token)
        .map_err(|_| "TX probe build")?;
    check(tx_disconnect::output_isolated(), "TX probe pad isolation")?;
    let capacity = u32::from(tx.capacity());
    let words: &[usize] = if full { &[257] } else { &WORDS };
    let trials = if full {
        TRIALS_PER_LAYOUT
    } else {
        TRIALS_PER_SIZE
    };
    for &n in words {
        for trial in 0..trials {
            (sm, tx) = abort(sm, tx, dma, lease, wait, run, n, trial, capacity, full)?;
        }
    }
    let (token, mut pins) = sm.uninit(rx, tx);
    *output = pins.take();
    Ok(token)
}

type Recovered<'p, 'io, const SM: u8> = (StateMachine<'p, 'io, SM, Stopped>, Tx<SM, FifoIrq>);

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn abort<'p, 'io, const SM: u8>(
    mut sm: StateMachine<'p, 'io, SM, Stopped>,
    mut tx: Tx<SM, FifoIrq>,
    dma: &mut Channels<'_>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
    n: usize,
    trial: u32,
    capacity: u32,
    full: bool,
) -> Checked<Recovered<'p, 'io, SM>> {
    let sample = Sample {
        run,
        sm: SM,
        channel: if full { 0 } else { 7 },
        capacity,
        n,
        trial,
        full,
        seed: seed::<SM>(run, trial, n, false),
    };
    sm.restart();
    prepare(lease, n, sample.seed, false)?;
    let source = lease.as_slice().as_ptr() as u32;
    for _ in 0..capacity {
        check(tx.write(PREFILL), "TX abort prefill")?;
    }
    let mut endpoint = tx.into_dma(sm);
    let mut transfer = dma_error(dma.start(full, lease, &mut endpoint), "TX abort start")?;
    let stop = sample.stop(&mut transfer, wait, source)?;
    reclaim(transfer.into(), Err(Error::Cancelled))?;
    (sm, tx) = endpoint.try_into_inner().map_err(|_| "TX abort claim")?;
    let reuse = sample.prepare_reuse(lease)?;
    sm.restart();

    let mut endpoint = tx.into_dma(sm);
    let mut transfer = dma_error(dma.start(full, lease, &mut endpoint), "TX reuse start")?;
    dma_error(
        transfer.polling().wait_until(deadline(COMPLETION)),
        "TX reuse completion",
    )?;
    reclaim(transfer.into(), Ok(()))?;
    (sm, tx) = endpoint.try_into_inner().map_err(|_| "TX reuse claim")?;
    sample.verify_reuse(lease, reuse, stop, dma.sequence)?;
    dma.sequence += 1;
    Ok((sm, tx))
}

struct Sample {
    run: u32,
    sm: u8,
    channel: u8,
    capacity: u32,
    n: usize,
    trial: u32,
    full: bool,
    seed: u32,
}

struct Stop {
    start: u32,
    stop: u32,
    source: u32,
    sar: u32,
    enabled: u32,
    status: u32,
    data: u32,
    terminal: u32,
    reopens: u16,
    pulls: u16,
    markers: u32,
    entry: u32,
    queued: u32,
    quiet: u32,
    prefix: usize,
}

struct Reuse {
    quiet: u32,
    words: usize,
    seed: u32,
}

impl Sample {
    fn instr(&self) -> usize {
        regs::pio_dreq_ctrl(self.sm, false) - 8
    }

    #[inline(never)]
    fn stop(
        &self,
        transfer: &mut PioTxTransfer<'_, rp1::DmaMode>,
        wait: &mut WaitTimer,
        source: u32,
    ) -> Checked<Stop> {
        let Self {
            run,
            sm,
            channel,
            capacity,
            n,
            trial,
            full,
            seed,
        } = *self;
        let address = regs::pio_dreq_ctrl(sm, false);
        let instr = self.instr();
        let initial = read(address);
        write(address, 0);
        check(
            initial & (1 << 30) == 0 && tx_level(sm) == capacity,
            "TX abort prefill changed",
        )?;
        // Channel 7's 16 prefetched words fit in the joined FIFO.
        let markers = if full {
            capacity
        } else if n == 257 {
            0
        } else {
            trial % 3
        };
        for _ in markers..capacity {
            write(instr, 0x8080); // PULL NOBLOCK
        }
        Timer::new()
            .delay_polling(Duration::micros(20))
            .map_err(|_| "TX prefetch timer")?;
        let enabled = read(BASE + common::CHEN);
        let dma = BASE + CHANNEL_BASE + usize::from(channel) * CHANNEL_STRIDE;
        let status = read(dma + ch::INTSTATUS);
        let data = read(dma + ch::STATUS_H);
        let sar = read(dma + ch::SAR);
        let entry = tx_level(sm);
        check(
            enabled & (1 << channel) != 0 && status == 0 && sar > source && entry == markers,
            "TX abort in flight",
        )?;
        let end = deadline(950);
        let start = tick();
        let result = transfer.blocking(wait).cancel_until(end);
        let stop = tick();
        let terminal = transfer.terminal_status();
        let drain = transfer.tx_drain();
        let reopens = drain.reopens;
        let pulls = drain.pulls;
        let failure = if result.is_err() {
            Some("TX abort unproven")
        } else {
            check(
                terminal & (int::CH_DISABLED | int::DMA_TFR_DONE) != 0,
                "TX abort terminal",
            )?;
            check(elapsed(start, stop) + 1 <= WINDOW, "TX abort stop bound")?;
            let unexpected = if full {
                pulls == 0
            } else {
                pulls != 0 || reopens == 0
            };
            unexpected.then_some("TX drain path")
        };
        if let Some(failure) = failure {
            let level = tx_level(sm);
            let _ = match result {
                Err(error) => log!("PIO_TX_CANCEL_FAIL error={error:?}"),
                Ok(()) => log!("PIO_TX_PATH_FAIL"),
            };
            // Both failures share the formatter to fit the SRAM budget.
            let _ = log!(
                " run={run} sm={sm} channel={channel} capacity={capacity} words={n} trial={trial} start={start} stop={stop} reopens={reopens} pulls={pulls} entry={entry} level={level} terminal={terminal} sar={sar} source={source}\n"
            );
            return Err(failure);
        }
        check(
            read(address) & DREQ_EN == 0 && read(BASE + common::CHEN) & (1 << channel) == 0,
            "TX abort retirement",
        )?;
        let queued = tx_level(sm);
        let quiet = quiet_level(sm, queued)?;
        let mut prefix = 0;
        if !full {
            check(queued >= markers, "TX abort prefix marker")?;
            prefix = (queued - markers) as usize;
            check(prefix <= n, "TX abort prefix length")?;
            for j in 0..queued {
                let expected = if j < markers {
                    PREFILL
                } else {
                    word(seed, (j - markers) as usize)
                };
                check(read_word(instr) == expected, "TX abort prefix content")?;
            }
            check(tx_level(sm) == 0, "TX abort extra prefix")?;
        }
        Ok(Stop {
            start,
            stop,
            source,
            sar,
            enabled,
            status,
            data,
            terminal,
            reopens,
            pulls,
            markers,
            entry,
            queued,
            quiet,
            prefix,
        })
    }

    #[inline(never)]
    fn prepare_reuse(&self, lease: &mut Lease<'_>) -> Checked<Reuse> {
        check(tx_level(self.sm) == 0, "TX abort retained data")?;
        let quiet = if self.full {
            quiet_level(self.sm, 0)?
        } else {
            0
        };
        check(
            read(regs::pio_fdebug()) & (0x0101_0101 << self.sm) == 0,
            "TX abort FDEBUG",
        )?;
        verify_memory(lease, self.n, self.seed, false)?;
        let seed = self.seed ^ 0x3a66_12fd;
        let words = if self.full { 7 } else { 1 };
        prepare(lease, words, seed, false)?;
        Ok(Reuse { quiet, words, seed })
    }

    #[inline(never)]
    fn verify_reuse(
        &self,
        lease: &mut Lease<'_>,
        reuse: Reuse,
        proof: Stop,
        seq: u32,
    ) -> Checked<()> {
        let Self {
            run,
            sm,
            channel,
            capacity,
            n,
            trial,
            full,
            ..
        } = *self;
        let Reuse {
            quiet: reclaim_quiet,
            words: reuse_words,
            seed,
        } = reuse;
        check(tx_level(sm) as usize == reuse_words, "TX reuse word count")?;
        for i in 0..reuse_words {
            check(read_word(self.instr()) == word(seed, i), "TX reuse content")?;
        }
        check(tx_level(sm) == 0, "TX reuse extra data")?;
        check(
            read(regs::pio_fdebug()) & (0x0101_0101 << sm) == 0,
            "TX reuse FDEBUG",
        )?;
        verify_memory(lease, reuse_words, seed, false)?;

        let Stop {
            start,
            stop,
            source,
            sar,
            enabled,
            status,
            data,
            terminal,
            reopens,
            pulls,
            markers,
            entry,
            queued,
            quiet,
            prefix,
        } = proof;
        let tag = if full { "PIO_TX_FULL" } else { "PIO_TX_ABORT" };
        record(format_args!(
            "{tag} run={run} seq={seq} sm={sm} channel={channel} capacity={capacity} words={n} trial={trial} start={start} stop={stop} terminal={terminal} prefix={prefix} marker={markers} en={enabled} status={status} dmac_data={data} sar={sar} source={source} entry={entry} reopens={reopens} pulls={pulls} queued={queued} quiet={quiet} reclaim_quiet={reclaim_quiet} reuse_words={reuse_words}"
        ))
    }
}

#[inline(never)]
fn record(args: fmt::Arguments<'_>) -> Checked<()> {
    let mut uart = uart0::Uart(Some(0x811c_9dc5));
    fmt::write(&mut uart, args).map_err(|_| "TX row UART")?;
    log!(" sum={}\n", uart.0.unwrap()).map_err(|_| "TX checksum UART")?;
    // Leave a gap after the last stop bit for the USB serial receiver.
    until(|| read(uart0::FLAGS) & uart0::BUSY == 0, 10_000)?;
    Timer::new()
        .delay_polling(Duration::micros(2_000))
        .map_err(|_| "TX UART pacing timer")
}

fn quiet_level(sm: u8, expected: u32) -> Checked<u32> {
    let start = tick();
    loop {
        check(tx_level(sm) == expected, "TX abort late write")?;
        let span = elapsed(start, tick());
        if span > QUIET_US {
            return Ok(span - 1);
        }
    }
}

fn tx_level(sm: u8) -> u32 {
    if (read(regs::pio_flevel2()) >> (sm * 8)) & 1 != 0 {
        16
    } else {
        level(sm, false)
    }
}

fn read_word(instr: usize) -> u32 {
    let mut word = 0;
    write(instr, 0x8080); // PULL NOBLOCK
    // The pad and its output enable are disconnected while reading the PIO latch.
    for bit in 0..32 {
        write(instr, 0x6001); // OUT PINS, 1
        word |= ((read(PADOUT) >> 12) & 1) << bit;
    }
    word
}
