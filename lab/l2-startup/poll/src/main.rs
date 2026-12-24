//! `ping-poll` with a lab startup, one row of `lab/l2-startup/README.md` per feature:
//! - `h1`: one 120 s `enable` whose ignored requests are counted (`../../ignored.rs`).
//! - `h2`: `enable` again after each local timeout.
//! - `h5`: a normal start, then `EPOCH` and `BOOT_EPOCH` move on commands from Linux.
#![no_std]
#![no_main]
use ping_firmware::{
    VALUES, heartbeat, heartbeat::Heartbeat, increment, poll, probe_spi0, proc0_ready, proc1_ready,
};
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    log,
};
use rp1_rt::{Proc0, Proc1, entry, interrupt};

rp1_rt::bind!();

#[cfg(any(
    all(feature = "h1", any(feature = "h2", feature = "h5")),
    all(feature = "h2", feature = "h5"),
    not(any(feature = "h1", feature = "h2", feature = "h5"))
))]
compile_error!("select one row: h1, h2 or h5");

#[path = "../../words.rs"]
mod words;

#[cfg(feature = "h1")]
#[path = "../../ignored.rs"]
mod ignored;
#[cfg(feature = "h1")]
#[path = "h1.rs"]
mod row;
#[cfg(feature = "h2")]
#[path = "h2.rs"]
mod row;
#[cfg(feature = "h5")]
#[path = "h5.rs"]
mod row;

ping_firmware::log_sink!();

#[path = "../../../ping-firmware/aliases.rs"]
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
    let mut row = row::start(&mut sys.pcie, &mut irq, p.wait_timer);

    let mut rx = VALUES.consumer(&mut core);
    let mut channel = Some(p.link.open().expect("channel open failed").channel);
    loop {
        if let Some(endpoint) = channel.as_mut()
            && let Err(error) = endpoint.respond(1, |nonce| nonce)
        {
            let _ = log!("channel stopped: {error}\n");
            channel = None;
        }
        row.service();
        heartbeat.report();
        if let Some(value) = rx.pop() {
            log!("proc0 received {}\n", value).unwrap();
        }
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
    run(p.link.open().expect("link open failed"))
}

fn run(link: rp1::link::Proc1Link) -> ! {
    let mut ping = link.ping;
    let mut probe = poll::Probe::new();
    loop {
        // Polled: the next pass drains what one pass left.
        let _ = ping
            .serve(8, |value| probe.reply(value))
            .expect("ping serve failed");
    }
}
