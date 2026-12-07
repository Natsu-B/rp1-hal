use crate::*;
use core::sync::atomic::{AtomicU32, Ordering};
use rp1_hal::{
    dma::{Error, Lease},
    gpio::{PadConfig, Pull},
    pac::dw_axi_dmac::{BASE, ch, common, int},
    pio::{InitialOutput, PIO, PIOBuilder, Pins, PioPin, StateMachine, Stopped, Tx, pio_asm},
    timer::WaitTimer,
};
use rp1_rt::shared;

const PAD12: usize = 0x400f_0004 + 12 * 4;
const PAD22: usize = 0x400f_0004 + 22 * 4;
const CTRL12: usize = 0x400d_0004 + 12 * 8;
const CTRL22: usize = 0x400d_0004 + 22 * 8;
const STATUS22: usize = CTRL22 - 4;
const INPUT: usize = 0x400e_0008;
const PIO_CTRL: usize = 0xf000_0000;
const OD: u32 = 1 << 7;
const OE_DISABLED: u32 = 2 << 14;
const FALL: u32 = 1 << 20;
const RISE: u32 = 1 << 21;
const WATCH: u32 = 1_000;

struct Monitor {
    request: AtomicU32,
    state: AtomicU32,
    trace: [AtomicU32; 8],
}

// Each shared word has a single writer and uses only loads and stores.
unsafe impl rp1_proto::SharedSafe for Monitor {}

#[shared]
static MONITOR: Monitor = Monitor {
    request: AtomicU32::new(0),
    state: AtomicU32::new(0),
    trace: [const { AtomicU32::new(0) }; 8],
};

fn input_high() -> bool {
    read(INPUT) & (1 << 22) != 0
}

fn pad_safe() -> bool {
    read(PAD22) & 0xcc == 0xc0 && read(CTRL22) & (3 << 14) == OE_DISABLED
}

pub fn output_isolated() -> bool {
    read(PAD12) & OD != 0 && read(CTRL12) & (3 << 14) == OE_DISABLED
}

pub fn monitor() -> ! {
    loop {
        let up = loop {
            match MONITOR.request.load(Ordering::Acquire) {
                0 => rp1_rt::wait_for_event(),
                1 => break false,
                _ => break true,
            }
        };
        // An interrupt across the OD write would widen the measured decay.
        let trace = rp1_rt::interrupt::__primask_free(|| capture(up));
        for (target, value) in MONITOR.trace.iter().zip(trace) {
            target.store(value, Ordering::Relaxed);
        }
        MONITOR.state.store(2, Ordering::Release);
        rp1_rt::send_event();
        while MONITOR.request.load(Ordering::Acquire) != 0 {
            rp1_rt::wait_for_event();
        }
        MONITOR.state.store(0, Ordering::Release);
        rp1_rt::send_event();
    }
}

fn capture(up: bool) -> [u32; 8] {
    let start = tick();
    let mut prior = start;
    let mut isolated = None;
    let mut reached = None;
    let mut witness = 0;
    MONITOR.state.store(1, Ordering::Release);
    rp1_rt::send_event();
    while elapsed(start, tick()) < 2 * WATCH {
        let before = tick();
        if read(PAD12) & OD != 0 {
            isolated.get_or_insert((prior, tick()));
            if read(CTRL12) & (3 << 14) == OE_DISABLED
                && read(PIO_CTRL) & 1 == 0
                && read(regs::pio_dreq_ctrl(0, false)) & DREQ_EN != 0
                && read(BASE + common::CHEN) & 1 != 0
            {
                witness = 1;
            }
            if input_high() == up {
                reached.get_or_insert(tick());
            }
            if let Some(reached) = reached
                && elapsed(reached, tick()) >= WATCH
            {
                break;
            }
        } else {
            prior = before;
        }
    }
    let (od_lo, od_hi) = isolated.unwrap_or((start, 0));
    [
        od_lo,
        od_hi,
        reached.unwrap_or(0),
        tick(),
        read(STATUS22) & (FALL | RISE),
        u32::from(input_high()),
        witness,
        u32::from(pad_safe()),
    ]
}

fn arm(up: bool) -> Checked<()> {
    write(CTRL22 + 0x2000, 1 << 28);
    MONITOR.request.store(1 + u32::from(up), Ordering::Release);
    rp1_rt::send_event();
    until(|| MONITOR.state.load(Ordering::Acquire) == 1, 100)
}

fn collect() -> Checked<[u32; 8]> {
    until(|| MONITOR.state.load(Ordering::Acquire) == 2, 2 * WATCH)?;
    let trace = core::array::from_fn(|i| MONITOR.trace[i].load(Ordering::Relaxed));
    MONITOR.request.store(0, Ordering::Release);
    rp1_rt::send_event();
    until(|| MONITOR.state.load(Ordering::Acquire) == 0, 100)?;
    Ok(trace)
}

pub struct Fixture {
    pub output: Option<PioPin<12>>,
    input: Option<PioPin<22>>,
}

impl Fixture {
    pub fn new(output: PioPin<12>, input: PioPin<22>) -> Self {
        write(PAD22, 0xc0);
        write(0x400e_3004, 1 << 22);
        write(CTRL22, OE_DISABLED | 5);
        Self {
            output: Some(output),
            input: Some(input),
        }
    }

    pub fn run(
        &mut self,
        mut token: Sm<0>,
        pio: &PIO,
        dma: &mut Dma<0>,
        lease: &mut Lease<'_>,
        wait: &mut WaitTimer,
        run: u32,
    ) -> Checked<Sm<0>> {
        check(pad_safe(), "GPIO22 input")?;
        let pulse = pio_asm!(
            "set pins, 0 [31]",
            "set pins, 1",
            "set x, 17",
            "high:",
            "jmp x-- high [31]",
            "set pins, 0",
            ".wrap_target",
            "nop",
            ".wrap",
        );
        let program = pio.install(&pulse.program).map_err(|_| "pulse program")?;
        for (kind, trials) in [("ref", 8), ("cal", 16), ("tx", 8)] {
            for up in [false, true] {
                if kind == "ref" && up {
                    continue;
                }
                for trial in 0..trials {
                    token = self.sample(token, &program, dma, lease, wait, run, kind, up, trial)?;
                }
            }
        }
        program.uninstall().map_err(|_| "pulse uninstall")?;
        Ok(token)
    }

    pub fn restart_after_cancel(
        &mut self,
        token: Sm<0>,
        pio: &PIO,
        dma: &mut Dma<0>,
        lease: &mut Lease<'_>,
        wait: &mut WaitTimer,
        run: u32,
    ) -> Checked<Sm<0>> {
        let manual = pio_asm!(
            ".wrap_target",
            "again:",
            "mov y, status",
            "jmp !y receive",
            "jmp again",
            "receive:",
            "pull noblock",
            "mov isr, osr",
            "push noblock",
            "out x, 32",
            "jmp !x again",
            "set pins, 1 [31]",
            "set pins, 0",
            ".wrap",
        );
        let auto = pio_asm!(
            // Set the shift count without changing the stale bits under test.
            "mov osr, osr",
            "out pins, 1",
            "out null, 31",
            ".wrap_target",
            "again:",
            "mov y, status",
            "jmp !y receive",
            "jmp !osre receive",
            "jmp again",
            "receive:",
            "out isr, 32",
            "push noblock",
            ".wrap",
            "set pins, 1 [31]",
            "jmp again",
        );
        let mut token = token;
        for (autopull, code, stale_offset) in
            [(false, &manual.program, 8), (true, &auto.program, 9)]
        {
            let program = pio.install(code).map_err(|_| "restart program")?;
            token = self.restart_sample(
                token,
                &program,
                dma,
                lease,
                wait,
                run,
                autopull,
                stale_offset,
            )?;
            program.uninstall().map_err(|_| "restart uninstall")?;
        }
        Ok(token)
    }

    #[allow(clippy::too_many_arguments)]
    fn restart_sample(
        &mut self,
        token: Sm<0>,
        program: &InstalledProgram<'_>,
        dma: &mut Dma<0>,
        lease: &mut Lease<'_>,
        wait: &mut WaitTimer,
        run: u32,
        autopull: bool,
        stale_offset: u8,
    ) -> Checked<Sm<0>> {
        let pins = Pins::new()
            .output(
                self.output.take().ok_or("restart output held")?,
                PadConfig::OUTPUT_DEFAULT,
                InitialOutput::Low,
            )
            .input(
                self.input.take().ok_or("restart input held")?,
                PadConfig::INPUT_DEFAULT.with_pull(Pull::None),
            );
        let (sm, mut rx, mut tx) = PIOBuilder::from_installed_program(program)
            .clock_divisor_fixed_point(200, 0)
            .set_pins(12, 1)
            .out_pins(12, 1)
            .autopull(autopull)
            .pins(pins)
            .mov_status(ECHO_STATUS)
            .build(token)
            .map_err(|_| "restart build")?;
        let entry = sm.instruction_address();
        let stale = entry + stale_offset;
        let instr = regs::pio_dreq_ctrl(0, false) - 8;
        write(instr, u32::from(stale));
        check(
            sm.instruction_address() == stale,
            "restart stale PC fixture",
        )?;
        write(instr, 0xa0eb); // MOV OSR, ~NULL
        write(instr, 0xa0c7); // MOV ISR, OSR
        write(instr, 0x8000); // PUSH NOBLOCK
        write(instr, 0xa0c7); // MOV ISR, OSR
        for _ in 0..tx.capacity() {
            check(tx.write(PREFILL), "restart prefill")?;
        }
        let seed = seed::<0>(run, 0, 257, false);
        prepare(lease, 257, seed, false)?;
        let mut endpoint = tx.into_dma(sm);
        let proof = cancel_restart(dma, lease, &mut endpoint, wait)?;
        let (mut sm, tx) = endpoint
            .try_into_inner()
            .map_err(|_| "restart TX reclaim")?;
        check(
            tx.level() == 0 && sm.instruction_address() == stale,
            "restart reclaimed state",
        )?;
        check(rx.read() == Some(PREFILL), "restart preserved RX")?;
        check(rx.is_empty(), "restart extra RX")?;
        if autopull {
            check(
                read(regs::pio_dreq_ctrl(0, false) - 16) & (1 << 17) != 0,
                "restart autopull restore",
            )?;
            // Read the reclaimed OSR before restarting the program.
            write(instr, 0xa0c7); // MOV ISR, OSR
            write(instr, 0x8000); // PUSH NOBLOCK
            check(rx.read() == Some(0), "restart retained OSR")?;
        }
        verify_memory(lease, 257, seed, false)?;
        let (rejected, error) = sm
            .start()
            .err()
            .ok_or("restart stale start accepted")?
            .into_parts();
        check(
            error == rp1_hal::Error::Precondition,
            "restart start refusal",
        )?;
        sm = rejected;
        sm.restart();
        let pc = sm.instruction_address();
        check(pc == entry, "restart entry PC")?;
        let running = sm.start().map_err(|_| "restart start")?;
        let observed = no_restart_edge()?;
        check(rx.is_empty(), "restart unsolicited echo")?;

        let next = seed ^ 0x1b79_a6cc;
        let echo = restart_echo(dma, lease, running, &mut rx, tx, next)?;
        let RestartEcho {
            sm,
            tx,
            value,
            expected,
        } = echo;
        let (token, mut pins) = sm.uninit(rx, tx);
        self.output = pins.take();
        self.input = pins.take();
        let RestartStop {
            start,
            stop,
            terminal,
            pulls,
            reopens,
        } = proof;
        let autopull = u8::from(autopull);
        log!("PIO_TX_RESTART run={run} autopull={autopull} start={start} stop={stop} terminal={terminal} pulls={pulls} reopens={reopens} stale={stale} entry={entry} pc={pc} observed={observed} echo={value} expected={expected}\n").unwrap();
        Ok(token)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample(
        &mut self,
        token: Sm<0>,
        program: &InstalledProgram<'_>,
        dma: &mut Dma<0>,
        lease: &mut Lease<'_>,
        wait: &mut WaitTimer,
        run: u32,
        kind: &'static str,
        up: bool,
        trial: u32,
    ) -> Checked<Sm<0>> {
        let output = self.output.take().ok_or("pulse fixture held")?;
        let input = self.input.take().ok_or("pulse input held")?;
        let pad = if up {
            PadConfig::OUTPUT_DEFAULT.with_pull(Pull::Up)
        } else {
            PadConfig::OUTPUT_DEFAULT
        };
        let pins = Pins::new()
            .output(output, pad, InitialOutput::Low)
            .input(input, PadConfig::INPUT_DEFAULT.with_pull(Pull::None));
        let (stopped, rx, mut tx) = PIOBuilder::from_installed_program(program)
            .clock_divisor_fixed_point(200, 0)
            .set_pins(12, 1)
            .pins(pins)
            .build(token)
            .map_err(|_| "pulse build")?;
        if kind == "tx" {
            prepare(lease, 257, 0xfadace21, false)?;
            for _ in 0..8 {
                check(tx.write(PREFILL), "pulse prefill")?;
            }
        }
        let running = stopped.start().map_err(|_| "pulse start")?;
        check(!input_high(), "pulse low preamble")?;
        let rise = edge(true, 100)?;
        let mut terminal = 0;
        let mut preactive = 0;
        let mut reopens = 0;
        let mut pulls = 0;
        let (sm, tx, trace, cancel) = match kind {
            "ref" => {
                let (fall_lo, fall_hi) = edge(false, 800)?;
                (
                    running.stop(),
                    tx,
                    [fall_lo, fall_hi, 0, 0, 0, 0, 0, 1],
                    (0, 0),
                )
            }
            "cal" => {
                arm(up)?;
                let before = tick();
                let stopped = running.stop();
                let after = tick();
                (stopped, tx, collect()?, (before, after))
            }
            _ => {
                let mut tx = tx.into_dma(running);
                let mut transfer = dma_error(dma.try_start_to_pio(lease, &mut tx), "pulse arm")?;
                preactive = u32::from(
                    read(BASE + common::CHEN) & 1 != 0
                        && read(dma_reg::<0>(ch::INTSTATUS)) == 0
                        && level(0, false) == 8
                        && input_high(),
                );
                check(preactive == 1, "pulse DMA in flight")?;
                arm(up)?;
                let before = tick();
                let decision = transfer.blocking(wait).cancel_until(deadline(950));
                let after = tick();
                let trace = collect()?;
                terminal = transfer.terminal_status();
                let drain = transfer.tx_drain();
                reopens = drain.reopens;
                pulls = drain.pulls;
                if let Err(error) = decision {
                    log!(
                        "PIO_S1_STOP_FAIL run={run} up={} trial={trial} error={error:?}\n",
                        u8::from(up)
                    )
                    .unwrap();
                    return Err("pulse DMA stop");
                }
                reclaim(transfer.into(), Err(Error::Cancelled))?;
                let (sm, tx) = tx.try_into_inner().map_err(|_| "pulse DMA claim")?;
                (sm, tx, trace, (before, after))
            }
        };
        let pad = read(PAD12);
        let oe = read(CTRL12);
        let ctrl = read(PIO_CTRL);
        let (token, mut pins) = sm.uninit(rx, tx);
        self.output = pins.take();
        self.input = pins.take();
        let [od_lo, od_hi, reached, observed, edges, level, order, safe] = trace;
        log!("PIO_S1 run={run} kind={kind} up={} trial={trial} rise_lo={} rise_hi={} od_lo={od_lo} od_hi={od_hi} reached={reached} observed={observed} edges={edges} level={level} order={order} safe={safe} pad={pad} oe={oe} ctrl={ctrl} active={preactive} terminal={terminal} reopens={reopens} pulls={pulls} cancel_lo={} cancel_hi={}\n",
            u8::from(up), rise.0, rise.1, cancel.0, cancel.1).unwrap();
        Ok(token)
    }
}

fn edge(high: bool, limit: u32) -> Checked<(u32, u32)> {
    let start = tick();
    let mut lower = start;
    while elapsed(start, tick()) < limit {
        let before = tick();
        if input_high() == high {
            return Ok((lower, tick()));
        }
        lower = before;
    }
    Err("pulse edge")
}

struct RestartStop {
    start: u32,
    stop: u32,
    terminal: u32,
    pulls: u16,
    reopens: u16,
}

fn cancel_restart(
    dma: &mut Dma<0>,
    lease: &mut Lease<'_>,
    endpoint: &mut rp1_hal::dma::PioTx<'_, '_, 0, FifoIrq>,
    wait: &mut WaitTimer,
) -> Checked<RestartStop> {
    let mut transfer = dma_error(dma.try_start_to_pio(lease, endpoint), "restart DMA start")?;
    check(
        read(BASE + common::CHEN) & 1 != 0
            && read(dma_reg::<0>(ch::INTSTATUS)) == 0
            && level(0, false) == 8,
        "restart DMA in flight",
    )?;
    let start = tick();
    dma_error(
        transfer.blocking(wait).cancel_until(deadline(950)),
        "restart DMA cancel",
    )?;
    let stop = tick();
    let terminal = transfer.terminal_status();
    let drain = transfer.tx_drain();
    check(
        terminal & (int::CH_DISABLED | int::DMA_TFR_DONE) != 0,
        "restart terminal",
    )?;
    check(
        elapsed(start, stop) + 1 <= WINDOW && drain.pulls > 0,
        "restart stop proof",
    )?;
    check(pad_safe() && !input_high(), "restart GPIO22 input")?;
    write(CTRL22 + 0x2000, 1 << 28);
    reclaim(transfer.into(), Err(Error::Cancelled))?;
    Ok(RestartStop {
        start,
        stop,
        terminal,
        pulls: drain.pulls,
        reopens: drain.reopens,
    })
}

fn no_restart_edge() -> Checked<u32> {
    let observed_from = tick();
    loop {
        check(
            !input_high() && read(STATUS22) & (FALL | RISE) == 0,
            "restart stray edge",
        )?;
        let span = elapsed(observed_from, tick());
        if span > WATCH {
            return Ok(span - 1);
        }
    }
}

struct RestartEcho<'program, 'pio> {
    sm: StateMachine<'program, 'pio, 0, Stopped>,
    tx: Tx<0, FifoIrq>,
    value: u32,
    expected: u32,
}

fn restart_echo<'program, 'pio>(
    dma: &mut Dma<0>,
    lease: &mut Lease<'_>,
    running: StateMachine<'program, 'pio, 0, rp1_hal::pio::Running>,
    rx: &mut Rx<0, FifoIrq>,
    tx: Tx<0, FifoIrq>,
    seed: u32,
) -> Checked<RestartEcho<'program, 'pio>> {
    prepare(lease, 1, seed, false)?;
    let mut endpoint = tx.into_dma(running);
    let mut transfer = dma_error(
        dma.try_start_to_pio(lease, &mut endpoint),
        "restart reuse start",
    )?;
    dma_error(
        transfer.polling().wait_until(deadline(COMPLETION)),
        "restart reuse completion",
    )?;
    reclaim(transfer.into(), Ok(()))?;
    if until(|| rx.level() != 0, COMPLETION).is_err() {
        log!(
            "PIO_TX_ECHO_FAIL pc={} fdebug={}\n",
            read(regs::pio_dreq_ctrl(0, false) - 12),
            read(regs::pio_fdebug()),
        )
        .unwrap();
        return Err("restart missing echo");
    }
    let value = rx.read().ok_or("restart missing echo")?;
    let expected = word(seed, 0);
    check(
        value == expected && rx.read().is_none(),
        "restart reuse data",
    )?;
    check(
        read(regs::pio_fdebug()) & 0x0101_0101 == 0,
        "restart FDEBUG",
    )?;
    verify_memory(lease, 1, seed, false)?;
    let (sm, tx) = endpoint
        .try_into_inner()
        .map_err(|_| "restart reuse reclaim")?;
    Ok(RestartEcho {
        sm,
        tx,
        value,
        expected,
    })
}
