use super::*;
use rp1_hal::pio::{PIO, pio_asm};

type Tokens = (Sm<0>, Sm<1>, Sm<2>, Sm<3>);
const CHANNEL: u8 = 7;
const EN: u32 = 1 << CHANNEL;
const TRIALS_PER_SIZE: u32 = 10;

pub(super) fn run(
    (a, b, c, d): Tokens,
    pio: &PIO,
    dma: &mut Dma<CHANNEL>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Tokens> {
    let echo = pio_asm!(
        ".wrap_target",
        "again:",
        "mov y, status",
        "jmp !y receive",
        "jmp again",
        "receive:",
        "pull noblock",
        "mov isr, osr",
        "push noblock",
        ".wrap",
    );
    let program = pio.install(&echo.program).map_err(|_| "TX echo program")?;
    Ok((
        run_sm(a, &program, dma, lease, wait, run)?,
        run_sm(b, &program, dma, lease, wait, run)?,
        run_sm(c, &program, dma, lease, wait, run)?,
        run_sm(d, &program, dma, lease, wait, run)?,
    ))
}

#[inline(never)]
fn run_sm<const SM: u8>(
    token: Sm<SM>,
    program: &InstalledProgram<'_>,
    dma: &mut Dma<CHANNEL>,
    lease: &mut Lease<'_>,
    wait: &mut WaitTimer,
    run: u32,
) -> Checked<Sm<SM>> {
    let (mut sm, mut rx, mut tx) = PIOBuilder::from_installed_program(program)
        .clock_divisor_fixed_point(200, 0)
        .build(token)
        .map_err(|_| "TX echo build")?;
    let execctrl = 0xf000_00d0 + usize::from(SM) * 0x20;
    write(execctrl, (read(execctrl) & 0x7fff_ffe0) | 1);
    for n in WORDS {
        for i in 0..TRIALS_PER_SIZE {
            let seed = seed::<SM>(run, i, n, false);
            sm.clear_fifos(&mut rx, &mut tx);
            sm.restart();
            prepare(lease, n, seed, false)?;
            let source = lease.as_slice().as_ptr() as u32;
            for _ in 0..8 {
                check(tx.write(PREFILL), "TX abort prefill")?;
            }
            let mut endpoint = tx.into_dma(sm);
            let mut transfer =
                dma_error(dma.try_start_to_pio(lease, &mut endpoint), "TX abort start")?;
            // Prefetch with DREQ blocked, then leave space to observe the entire written prefix.
            let address = ctrl(SM, false);
            let initial = read(address);
            write(address, 0);
            check(
                initial & (1 << 30) == 0 && level(SM, false) == 8,
                "TX abort prefill changed",
            )?;
            let marker_count = i % 3;
            for _ in marker_count..8 {
                write(address - 8, 0x8080); // PULL NOBLOCK with SM halted
            }
            check(level(SM, false) == marker_count, "TX abort isolated pulls")?;
            Timer::new()
                .delay_polling(Duration::micros(20))
                .map_err(|_| "TX prefetch timer")?;
            let enabled = read(BASE + common::CHEN);
            let status = read(dma_reg::<CHANNEL>(ch::INTSTATUS));
            let data = read(dma_reg::<CHANNEL>(ch::STATUS + 4));
            let sar = read(dma_reg::<CHANNEL>(ch::SAR));
            check(enabled & EN != 0 && status == 0, "TX abort in flight")?;
            let end = deadline(950);
            let start = tick();
            let result = transfer.cancel_until(wait, end);
            let stop = tick();
            let terminal = transfer.terminal_status();
            if let Err(error) = result {
                log!("PIO_TX_CANCEL_FAIL run={run} sm={SM} words={n} trial={i} start={start} stop={stop} error={error:?} enabled={enabled} status={status} data={data} sar={sar} source={source} level={} terminal={terminal}\n", level(SM, false)).unwrap();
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
            let queued = level(SM, false);
            check(queued >= marker_count, "TX abort prefix marker")?;
            let prefix = (queued - marker_count) as usize;
            check(prefix <= n, "TX abort prefix length")?;
            Timer::new()
                .delay_polling(Duration::micros(100))
                .map_err(|_| "TX late-write timer")?;
            check(
                level(SM, false) == queued && level(SM, true) == 0,
                "TX abort late write",
            )?;
            sm.restart();
            let running = sm.start().map_err(|_| "TX prefix echo start")?;
            for j in 0..queued {
                let expected = if j < marker_count {
                    PREFILL
                } else {
                    word(seed, (j - marker_count) as usize)
                };
                check(next_word(&mut rx)? == expected, "TX abort prefix content")?;
            }
            check(
                level(SM, false) == 0 && level(SM, true) == 0,
                "TX abort extra prefix",
            )?;
            check(read(FDEBUG) & (0x0101_0101 << SM) == 0, "TX abort FDEBUG")?;
            verify_memory(lease, n, seed, false)?;
            let next_seed = seed ^ 0x3a66_12fd;
            prepare(lease, 1, next_seed, false)?;
            let mut endpoint = tx.into_dma(running);
            let mut transfer =
                dma_error(dma.try_start_to_pio(lease, &mut endpoint), "TX reuse start")?;
            dma_error(
                transfer.wait_polling(deadline(COMPLETION)),
                "TX reuse completion",
            )?;
            reclaim(transfer, Ok(()))?;
            check(
                next_word(&mut rx)? == word(next_seed, 0),
                "TX reuse content",
            )?;
            check(
                level(SM, false) == 0 && level(SM, true) == 0,
                "TX reuse extra data",
            )?;
            (sm, tx) = endpoint.try_into_inner().map_err(|_| "TX reuse claim")?;
            check(read(FDEBUG) & (0x0101_0101 << SM) == 0, "TX reuse FDEBUG")?;
            verify_memory(lease, 1, next_seed, false)?;
            log!("PIO_TX_ABORT run={run} sm={SM} words={n} trial={i} start={start} stop={stop} terminal={terminal} prefix={prefix} marker={marker_count} en={enabled} status={status} dmac_data={data} sar={sar} source={source} guard=0 fdebug=0 late=0 reuse=1\n").unwrap();
        }
    }
    Ok(sm.uninit(rx, tx).0)
}

fn next_word<const SM: u8>(rx: &mut Rx<SM, FifoIrq>) -> Checked<u32> {
    until(|| !rx.is_empty(), COMPLETION)?;
    rx.read().ok_or("TX echo read")
}
