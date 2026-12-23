//! Size skeleton of a servo controller: platform start, a telemetry ring, a 1 kHz schedule and
//! one log line. The `outputs` feature adds the PWM and encoder drivers, `safety` its gate and
//! `lease` a duty from Linux under a lease. CI measures its size;
//! `ping-client`'s `servo-samples` reads the ring and `verify.py` judges a boot.
#![no_std]
#![no_main]

#[cfg(feature = "outputs")]
mod outputs;

use rp1_hal::{
    fugit::ExtU32,
    log,
    timer::{Timer, WaitTimer},
};
use rp1_link::OpenError;
use rp1_rt::{Proc0, Proc1, entry, isram};

rp1_rt::bind!();

// Shared with the Linux reader and the firmware build script.
include!("message.rs");

#[cfg(feature = "lease")]
include!("target.rs");

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[cfg(not(feature = "outputs"))]
#[entry(proc1)]
fn main1(_core: Proc1, p: rp1::Proc1Resources) -> ! {
    control(p.link, p.wait_timer, |_| (0, 0))
}

#[cfg(feature = "outputs")]
#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    outputs::run(p, &clocks)
}

/// The control loop never waits for Linux. Samples start once the link opens.
#[isram]
fn control(
    init: rp1::link::Proc1LinkInit,
    mut timer: WaitTimer,
    mut step: impl FnMut(&mut Option<rp1::link::Proc1Link>) -> (u32, u32),
) -> ! {
    let (mut init, mut link) = (Some(init), None);
    let mut overruns = 0;
    let mut tick = Timer::new().now();
    loop {
        tick += 1.millis();
        if Timer::new().now() >= tick {
            overruns += 1;
        }
        timer.delay_until(tick).unwrap();
        let (position, duty) = step(&mut link);
        match init.take().map(|token| token.try_open()) {
            Some(Ok(open)) => link = Some(open),
            Some(Err(OpenError::NotReady(token))) => init = Some(token),
            Some(Err(_)) => panic!("link open failed"),
            None => {}
        }
        if let Some(link) = &mut link {
            let at = Timer::new().now_32().ticks();
            let sample: Sample = [at, position, duty, overruns];
            // An overwrite ring accepts every sample. Reset is the only failure.
            link.samples.send(&sample).unwrap();
        }
    }
}
