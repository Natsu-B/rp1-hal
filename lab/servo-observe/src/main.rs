//! Observations of the servo outputs through the bench's loopbacks GPIO12 → GPIO22 and
//! GPIO13 → GPIO23, judged by `verify.py`. Without features: PWM0 duty updates captured by PIO
//! (`wrap.rs`). With `trips`: safety trips from a running output (`trips.rs`). See README.md.
#![no_std]
#![no_main]

#[cfg(feature = "trips")]
mod trips;
#[cfg(not(feature = "trips"))]
mod wrap;

use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    rp1_hal::log!("SOBS_BOOT PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    #[cfg(feature = "trips")]
    let _inputs = (p.pins.gpio22.into_input(), p.pins.gpio23.into_input());
    p.proc1.launch(&mut core).unwrap();
    #[cfg(feature = "trips")]
    trips::monitor_core(p.safety);
    #[cfg(not(feature = "trips"))]
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks =
        rp1_hal::clocks::Clocks::wait_from_proc0(&core, rp1_hal::fugit::ExtU32::millis(10))
            .unwrap();
    #[cfg(feature = "trips")]
    trips::owner(p, &clocks);
    #[cfg(not(feature = "trips"))]
    wrap::run(p, &clocks);
}

/// TIMER µs (low word).
fn now() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

fn since(start: u32) -> u32 {
    now().wrapping_sub(start)
}
