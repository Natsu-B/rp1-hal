//! Gate D quarantine image: an abort with payload outstanding keeps the channel, the lease and
//! the FIFO endpoint quarantined. No pin stimuli.
#![no_std]
#![no_main]

use pio_dma_parity::*;
use rp1_hal::{
    clocks::Clocks,
    dma::{Error, Lease},
    pac::dw_axi_dmac::{BASE, ch, common, int},
    pio::{InstalledProgram, PIOExt},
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
    // Painted for the same stack layout as the transfer image; not reported here.
    let _stack = unsafe { stack_watermark::paint() };
    let clocks = Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
    let (pio, sms) = p.pio.split_wait(&clocks).unwrap();
    let mut dma = p
        .dma
        .init(&clocks)
        .unwrap_or_else(|_| panic!("DMA init failed"));
    let pool = p.dma_pool;
    let wait = &mut { p.wait_timer };
    let lease = pool.lease(0, SLOT).unwrap();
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
    let mut ping = p
        .link
        .open()
        .unwrap_or_else(|_| panic!("link attachment failed"))
        .ping;
    log!("PIO_D_QUARANTINE_READY clk_hz={}\n", clocks.sys().raw()).unwrap();
    wait_for_trigger(&mut ping);
    let result = quarantine(sms.sm3, &program, &mut dma.ch7, &pool, lease, wait);
    log!(
        "PIO_D_QUARANTINE_END pass={} error={}\n",
        u8::from(result.is_ok()),
        result.err().unwrap_or("None")
    )
    .unwrap();
    park()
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
    write(regs::pio_dreq_ctrl(SM, false), 0);
    write(BASE + common::CHEN_H, (1 << 7) | (1 << 15));
    until(
        || read(dma_reg::<7>(ch::INTSTATUS)) & int::CH_ABORTED != 0,
        WINDOW,
    )?;
    let end = deadline(900);
    let start = tick();
    let decision = transfer.blocking(wait).cancel_until(end);
    let stop = tick();
    until(|| elapsed(start, tick()) > WINDOW, WINDOW + 2)?;
    let observed = tick();
    let transfer = match transfer.try_reclaim() {
        Err(transfer) => transfer,
        Ok(_) => return Err("reclaimed without proof"),
    };
    drop(transfer);
    let disabled = read(BASE + common::CHEN) & (1 << 7) == 0;
    let masked = read(regs::pio_dreq_ctrl(SM, false)) & DREQ_EN == 0;
    let terminal = read(dma_reg::<7>(ch::INTSTATUS));
    let fifo = level(SM, false);
    let fdebug = read(regs::pio_fdebug()) & (0x0101_0101 << SM);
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
