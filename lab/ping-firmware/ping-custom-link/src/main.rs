//! The IRQ link with custom doorbell handlers on both cores (GPIO24 on proc0, the link
//! doorbell on proc1).
#![no_std]
#![no_main]
use ping_firmware::{
    VALUES, heartbeat, heartbeat::Heartbeat, increment, probe_spi0, proc0_ready, proc1_ready,
};
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    log,
};
use rp1_link::{
    Progress,
    notify::{TerminalRelay, VectorOwner},
};
use rp1_rt::{Proc0, Proc1, entry, interrupt, isram};

rp1_rt::bind!();
ping_firmware::log_sink!();

#[path = "../../aliases.rs"]
mod messages;
use messages::{Nonce, Ping, Pong};

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    // Clocks (200 MHz clk_sys), Linux's blocks, the log, the PCIe endpoint (waits for Linux's
    // probe, about 3 s after RP1 starts) and the SCMI clock server.
    let mut sys =
        match rp1::platform::prepare(&mut core, p.platform).and_then(|prepared| prepared.start()) {
            Ok(sys) => sys,
            Err(_) => {
                let _ = log!("PLAT_INIT ok=0\n");
                panic!("platform init failed");
            }
        };
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    proc0_ready(&core);
    let mut bus = p
        .spi0
        .init(
            &sys.clocks,
            rp1_hal::spi::Config::new(10.MHz(), embedded_hal::spi::MODE_0),
        )
        .unwrap();
    let frequency = bus.frequency().raw();
    probe_spi0(frequency, bus.polling(), p.pins.gpio8);
    let mut heartbeat = Heartbeat::start(p.TIMER_ALARM0, p.irq.TIMER_0);
    p.proc1.launch(&mut core).unwrap();
    let mut irq = p.irq.IO_BANK0;
    rp1::link::enable_on_request(&mut sys.pcie, &mut irq, 10.secs()).expect("SHM enable failed");

    let mut rx = VALUES.consumer(&mut core);
    loop {
        heartbeat.report();
        if let Some(value) = rx.pop() {
            log!("proc0 received {}\n", value).unwrap();
        }
        rp1_rt::wait_for_event();
    }
}

#[interrupt(proc0)]
fn TIMER_0() {
    heartbeat::on_alarm();
}

#[entry(proc1)]
fn main1(mut core: Proc1, p: rp1::Proc1Resources) -> ! {
    proc1_ready();
    // ADC and I2C1 are declared on proc1: their drivers take the Clocks that proc0's
    // platform init published (proc0 launches proc1 only after that, so no wait).
    let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    let mut adc = p.adc.init(&clocks).unwrap();
    let temperature = adc
        .polling()
        .read_temperature_until(rp1_hal::timer::Deadline::after(1.millis()).unwrap())
        .unwrap();
    log!("proc1 temp_mc={temperature}\n").unwrap();
    let _i2c = p.i2c1.init(&clocks, rp1_hal::i2c::Speed::Standard).unwrap();
    let mut tx = VALUES.producer(&mut core);
    tx.push(increment(core::hint::black_box(41))).unwrap();
    let mut irq = p.irq.IO_BANK0;
    let link = p.link.open(&mut irq).expect("link open failed");
    run(link, p.host_irq)
}

#[isram]
fn run(link: rp1::link::Proc1Link, owner: VectorOwner) -> ! {
    let mut ping = link.ping;
    let mut channel = link.channel;
    let mut terminals = TerminalRelay::new(owner);
    loop {
        let rpc = ping.serve(8, |value| value).expect("ping serve failed");
        let echo = channel
            .respond(8, |value| value)
            .expect("channel serve failed");
        // Relay the other core's terminal status. The next event retries a failed pulse.
        terminals.relay(|error| {
            let _ = log!("terminal IRQ failed: {error:?}\n");
        });
        // Both endpoints share the doorbell. Arm both before sleeping.
        if rpc == Progress::Idle && echo == Progress::Idle {
            rp1_rt::wait_for_event();
        }
    }
}

#[interrupt(proc0)]
fn IO_BANK0() {
    // This hook owns GPIO24's force. Startup on GPIO26 is handled independently.
    unsafe { rp1::Doorbell0::new() }.ack_and_signal();
}

#[interrupt(proc1)]
fn IO_BANK0() {
    // The generated dispatcher services the startup kick before this hook.
    unsafe { rp1::Doorbell1::new() }.ack_and_signal();
}
