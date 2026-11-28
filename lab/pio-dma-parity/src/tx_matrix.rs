use super::*;
use rp1_hal::{
    gpio::PadConfig,
    pio::{Buffers, InitialOutput, PIO, Pins, PioPin, pio_asm},
};
use tx_disconnect::Fixture;

type Tokens = (Sm<0>, Sm<1>, Sm<2>, Sm<3>);
const CHANNEL: u8 = 7;
const EN: u32 = 1 << CHANNEL;
const TRIALS_PER_SIZE: u32 = 10;
const PADOUT: usize = 0xf000_0040;
const CAPACITY: u32 = 16;

pub(super) fn run(
    (a, b, c, d): Tokens,
    fixture: &mut Fixture,
    pio: &PIO,
    dma: &mut Dma<CHANNEL>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Tokens> {
    let idle = pio_asm!(".wrap_target", "nop", ".wrap");
    let program = pio.install(&idle.program).map_err(|_| "TX probe program")?;
    Ok((
        run_sm(a, &mut fixture.output, &program, dma, lease, wait, run)?,
        run_sm(b, &mut fixture.output, &program, dma, lease, wait, run)?,
        run_sm(c, &mut fixture.output, &program, dma, lease, wait, run)?,
        run_sm(d, &mut fixture.output, &program, dma, lease, wait, run)?,
    ))
}

#[inline(never)]
fn run_sm<const SM: u8>(
    token: Sm<SM>,
    output: &mut Option<PioPin<12>>,
    program: &InstalledProgram<'_>,
    dma: &mut Dma<CHANNEL>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Sm<SM>> {
    let pins = Pins::new().output(
        output.take().ok_or("TX probe pin held")?,
        PadConfig::OUTPUT_DEFAULT,
        InitialOutput::HiZLow,
    );
    let (mut sm, mut rx, mut tx) = PIOBuilder::from_installed_program(program)
        .out_pins(12, 1)
        .pins(pins)
        .buffers(Buffers::OnlyTx)
        .build(token)
        .map_err(|_| "TX probe build")?;
    check(tx_disconnect::output_isolated(), "TX probe pad isolation")?;
    // The joined FIFO can hold all 16 packed words from channel 7.
    let instr = ctrl(SM, false) - 8;
    for n in WORDS {
        for i in 0..TRIALS_PER_SIZE {
            let seed = seed::<SM>(run, i, n, false);
            sm.clear_fifos(&mut rx, &mut tx);
            sm.restart();
            prepare(lease, n, seed, false)?;
            let source = lease.as_slice().as_ptr() as u32;
            for _ in 0..CAPACITY {
                check(tx.write(PREFILL), "TX abort prefill")?;
            }
            let mut endpoint = tx.into_dma(sm);
            let mut transfer =
                dma_error(dma.try_start_to_pio(lease, &mut endpoint), "TX abort start")?;
            let address = ctrl(SM, false);
            let initial = read(address);
            write(address, 0);
            check(
                initial & (1 << 30) == 0 && tx_level(SM) == CAPACITY,
                "TX abort prefill changed",
            )?;
            let markers = if n == 257 { 0 } else { i % 3 };
            for _ in markers..CAPACITY {
                write(instr, 0x8080); // PULL NOBLOCK
            }
            check(tx_level(SM) == markers, "TX abort isolated pulls")?;
            Timer::new()
                .delay_polling(Duration::micros(20))
                .map_err(|_| "TX prefetch timer")?;
            let enabled = read(BASE + common::CHEN);
            let status = read(dma_reg::<CHANNEL>(ch::INTSTATUS));
            let data = read(dma_reg::<CHANNEL>(ch::STATUS + 4));
            let sar = read(dma_reg::<CHANNEL>(ch::SAR));
            check(
                enabled & EN != 0 && status == 0 && sar > source,
                "TX abort in flight",
            )?;
            let end = deadline(950);
            let start = tick();
            let result = transfer.cancel_until(wait, end);
            let stop = tick();
            let terminal = transfer.terminal_status();
            if let Err(error) = result {
                log!("PIO_TX_CANCEL_FAIL run={run} sm={SM} words={n} trial={i} start={start} stop={stop} error={error:?} enabled={enabled} status={status} data={data} sar={sar} source={source} level={} terminal={terminal}\n", tx_level(SM)).unwrap();
                return Err("TX abort unproven");
            }
            check(
                terminal & (int::CH_DISABLED | int::DMA_TFR_DONE) != 0,
                "TX abort terminal",
            )?;
            check(elapsed(start, stop) + 1 <= WINDOW, "TX abort stop bound")?;
            reclaim(transfer, Err(Error::Cancelled))?;
            (sm, tx) = endpoint.try_into_inner().map_err(|_| "TX abort claim")?;
            check(
                read(address) & DREQ_EN == 0 && read(BASE + common::CHEN) & EN == 0,
                "TX abort retirement",
            )?;
            let queued = tx_level(SM);
            check(queued >= markers, "TX abort prefix marker")?;
            let prefix = (queued - markers) as usize;
            check(prefix <= n, "TX abort prefix length")?;
            Timer::new()
                .delay_polling(Duration::micros(100))
                .map_err(|_| "TX late-write timer")?;
            check(tx_level(SM) == queued, "TX abort late write")?;
            for j in 0..queued {
                let expected = if j < markers {
                    PREFILL
                } else {
                    word(seed, (j - markers) as usize)
                };
                check(read_word(instr) == expected, "TX abort prefix content")?;
            }
            check(tx_level(SM) == 0, "TX abort extra prefix")?;
            check(read(FDEBUG) & (0x0101_0101 << SM) == 0, "TX abort FDEBUG")?;
            verify_memory(lease, n, seed, false)?;
            sm.restart();
            let next_seed = seed ^ 0x3a66_12fd;
            prepare(lease, 1, next_seed, false)?;
            let mut endpoint = tx.into_dma(sm);
            let mut transfer =
                dma_error(dma.try_start_to_pio(lease, &mut endpoint), "TX reuse start")?;
            dma_error(
                transfer.wait_polling(deadline(COMPLETION)),
                "TX reuse completion",
            )?;
            reclaim(transfer, Ok(()))?;
            (sm, tx) = endpoint.try_into_inner().map_err(|_| "TX reuse claim")?;
            check(tx_level(SM) == 1, "TX reuse word count")?;
            check(read_word(instr) == word(next_seed, 0), "TX reuse content")?;
            check(tx_level(SM) == 0, "TX reuse extra data")?;
            check(read(FDEBUG) & (0x0101_0101 << SM) == 0, "TX reuse FDEBUG")?;
            verify_memory(lease, 1, next_seed, false)?;
            log!("PIO_TX_ABORT run={run} sm={SM} words={n} trial={i} start={start} stop={stop} terminal={terminal} prefix={prefix} marker={markers} en={enabled} status={status} dmac_data={data} sar={sar} source={source} guard=0 fdebug=0 late=0 reuse=1\n").unwrap();
        }
    }
    let (token, mut pins) = sm.uninit(rx, tx);
    *output = pins.take();
    Ok(token)
}

fn tx_level(sm: u8) -> u32 {
    if (read(FLEVEL + 4) >> (sm * 8)) & 1 != 0 {
        CAPACITY
    } else {
        level(sm, false)
    }
}

fn read_word(instr: usize) -> u32 {
    let mut word = 0;
    write(instr, 0x8080); // PULL NOBLOCK
    // Read the PIO output latch while the pad and its output enable are disconnected.
    for bit in 0..32 {
        write(instr, 0x6001); // OUT PINS, 1
        word |= ((read(PADOUT) >> 12) & 1) << bit;
    }
    word
}
