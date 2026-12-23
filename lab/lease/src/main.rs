//! The lease of the safety outputs on the bench (README.md).
//!
//! proc0 is the monitor core. Its SysTick records every tick (`probe.rs`), and its thread prints
//! the records of the last ticks after each trip of a released arm, with what proc1 saw. proc1 owns
//! the outputs (EN on GPIO13, PWM0 channel 0 on GPIO12 at 100 Hz) and watches, in one loop, when
//! new words land in `LEASE` and the levels of both outputs at the loopback pads (`owner.rs`).
//! `ping-client`'s `lease` is the Linux side; `verify.py` judges both.
#![no_std]
#![no_main]

mod owner;
#[cfg(not(feature = "control"))]
mod probe;
mod report;
mod shared;

use rp1_hal::{clocks::Clocks, fugit::ExtU32, log};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

/// The arm the client holds and its duty, in PWM ticks.
type Target = [u32; 2];

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let _inputs = (p.pins.gpio22.into_input(), p.pins.gpio23.into_input());
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();
    log!(
        "LEASE_READY image={}\n",
        if cfg!(feature = "control") {
            "control"
        } else {
            "lease"
        }
    )
    .unwrap();
    report::run()
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    owner::run(p, &clocks)
}
