//! One image for the timer, monitoring and host IRQ RPC measurements.
#![no_std]
#![no_main]

mod alarm;
mod clock;
mod edge;
mod monitor;

#[path = "../control.rs"]
mod control;
#[path = "../../platform-vectors.rs"]
mod vectors;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Release},
};
use rp1_hal::{clocks, fugit::ExtU32, log};
use rp1_link::Progress;
use rp1_rt::{Proc0, Proc1, entry, interrupt, wait_for_event};

rp1_rt::bind!();

include!("message.rs");

// Each shared flag has one writer and uses only loads and stores.
#[unsafe(link_section = ".shared")]
static STARTED: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static PROC0_DONE: AtomicU32 = AtomicU32::new(0);

#[interrupt(proc0)]
fn TIMER_0() {
    alarm::on_irq::<0>();
}

#[interrupt(proc1)]
fn TIMER_1() {
    alarm::on_irq::<1>();
}

#[interrupt(proc0)]
fn SysTick() {
    monitor::on_tick();
}

#[interrupt(proc1)]
fn SysTick() {
    monitor::on_tick();
}

#[entry(proc0)]
fn proc0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .unwrap()
        .start()
        .unwrap();
    vectors::install(monitor::pcie, monitor::scmi);
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 60.secs()).unwrap();
    while STARTED.load(Acquire) == 0 {
        wait_for_event();
    }
    clock::check(0, sys.clocks.sys().raw());
    alarm::probes(&mut p.TIMER_ALARM0, &mut p.irq.TIMER_0);
    for loaded in [false, true] {
        alarm::measure(&mut p.TIMER_ALARM0, &mut p.irq.TIMER_0, loaded);
    }
    monitor::measure(&mut p.systick, &mut p.irq.TIMER_0, &sys.clocks);
    monitor::irq57();
    PROC0_DONE.store(1, Release);
    rp1_rt::send_event();
    loop {
        wait_for_event();
    }
}

#[entry(proc1)]
fn proc1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    let mut link = p.link.open(&mut p.irq.IO_BANK0).unwrap();
    loop {
        if link
            .ping
            .serve(1, |value| {
                assert_eq!(value, control::START);
                value
            })
            .unwrap()
            == Progress::More
        {
            break;
        }
        wait_for_event();
    }
    STARTED.store(1, Release);
    rp1_rt::send_event();
    let clocks = clocks::Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    clock::check(1, clocks.sys().raw());
    alarm::probes(&mut p.TIMER_ALARM1, &mut p.irq.TIMER_1);
    for loaded in [false, true] {
        alarm::measure(&mut p.TIMER_ALARM1, &mut p.irq.TIMER_1, loaded);
    }
    monitor::measure(&mut p.systick, &mut p.irq.TIMER_1, &clocks);
    while PROC0_DONE.load(Acquire) == 0 {
        wait_for_event();
    }
    alarm::load_reset();
    log!("PM_READY core=1\n").unwrap();
    loop {
        let mut finished = false;
        let progress = link
            .ping
            .serve(1, |value| match value {
                control::LOAD_ON => {
                    alarm::load_start(&mut p.TIMER_ALARM1, &mut p.irq.TIMER_1);
                    value
                }
                control::LOAD_OFF => alarm::load_stop(&mut p.TIMER_ALARM1, &mut p.irq.TIMER_1),
                control::LOAD_MISSED => alarm::load_missed(),
                control::FINISH => {
                    finished = true;
                    value
                }
                _ => {
                    monitor::echo_delay(&mut p.systick, &clocks);
                    value
                }
            })
            .unwrap();
        if finished {
            log!(
                "PM_END core=1 pulse_errors={}\n",
                link.ping.pulse_failures()
            )
            .unwrap();
        }
        if progress == Progress::Idle {
            wait_for_event();
        }
    }
}
