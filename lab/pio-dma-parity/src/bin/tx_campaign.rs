//! PIO TX campaign image: GPIO12 driven by PIO TX DMA and observed on GPIO22 (proc0 monitor)
//! through disconnect, cancellation and restart.
#![no_std]
#![no_main]

use pio_dma_parity::*;
use rp1_hal::{clocks::Clocks, pio::PIOExt, timer::Duration};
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
    tx_disconnect::monitor();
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
        let result = (|| {
            let (a, b, c, d) = tokens;
            let a = fixture.run(a, &pio, &mut dma.ch0, &mut lease, &mut wait, run)?;
            let a =
                fixture.restart_after_cancel(a, &pio, &mut dma.ch0, &mut lease, &mut wait, run)?;
            Ok::<_, &'static str>((a, b, c, d))
        })();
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
