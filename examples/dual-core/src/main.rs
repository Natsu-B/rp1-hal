//! Proc0 starts the platform and the 1 s heartbeat. Proc1 serves the `ping` RPC and the
//! `channel` echo to Linux.
#![no_std]
#![no_main]

mod heartbeat;

use rp1_hal::{fugit::ExtU32, log};
use rp1_link::{Progress, notify::VectorOwner};
use rp1_rt::{Proc0, Proc1, entry, isram, shared, sync::Spsc};

rp1_rt::bind!();

type Ping = u32;
type Pong = u32;
type Nonce = u32;

#[shared]
static VALUES: Spsc<u32, 8> = Spsc::new();

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    // Clocks (200 MHz clk_sys), Linux's blocks and the log; then the SCMI clock server and the
    // PCIe endpoint (waits for Linux's probe, about 3 s after RP1 starts).
    let prepared = rp1::platform::prepare(&mut core, p.platform).unwrap();
    let mut sys = prepared.start().unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let mut heartbeat = heartbeat::Heartbeat::start(p.TIMER_ALARM0, p.irq.TIMER_0);
    p.proc1.launch(&mut core).unwrap();
    // Returns once a Linux client has opened the link.
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, 10.secs()).unwrap();

    let mut values = VALUES.consumer(&mut core);
    loop {
        heartbeat.report();
        if let Some(value) = values.pop() {
            log!("proc0 received {value}\n").unwrap();
        }
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(mut core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    VALUES.producer(&mut core).push(42).unwrap();
    let link = p.link.open(&mut p.irq.IO_BANK0).unwrap();
    serve(link, p.host_irq)
}

// Keep the hot path of the service loop in ISRAM.
#[isram]
fn serve(link: rp1::link::Proc1Link, mut host_irq: VectorOwner) -> ! {
    let (mut ping, mut channel) = (link.ping, link.channel);
    let mut pulse_error_logged = false;
    loop {
        let rpc = ping.serve(8, |value| value).unwrap();
        let echo = channel.respond(8, |nonce| nonce).unwrap();
        relay_terminals(&mut host_irq, &mut pulse_error_logged);
        // Both endpoints share the doorbell. Check both before sleeping.
        if rpc == Progress::Idle && echo == Progress::Idle {
            rp1_rt::wait_for_event();
        }
    }
}

/// Tell Linux when the other core stops. The next event retries a failed pulse.
#[rp1_rt::cold]
fn relay_terminals(host_irq: &mut VectorOwner, logged: &mut bool) {
    if let Err(error) = host_irq.pulse_terminals()
        && !*logged
    {
        *logged = true;
        let _ = log!("terminal IRQ failed: {error:?}\n");
    }
}
