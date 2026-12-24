//! Row H1 with the vector owner on proc1: `ping-wake` with one 120 s `enable` whose ignored
//! requests are counted (`../../ignored.rs`). See `lab/l2-startup/README.md`.
#![no_std]
#![no_main]
use ping_firmware::{
    VALUES, heartbeat, heartbeat::Heartbeat, increment, probe_spi0, proc0_ready, proc1_ready, wake,
};
use ping_protocol::l2_startup::ENABLE_S;
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    log,
    platform::Pcie,
    timer::{Deadline, Duration, WaitTimer},
};
use rp1_link::notify::VectorOwner;
use rp1_rt::{Proc0, Proc1, entry, interrupt};

rp1_rt::bind!();
#[path = "../../ignored.rs"]
mod ignored;
#[path = "../../words.rs"]
mod words;
ping_firmware::log_sink!();

/// One absolute deadline for the bad request and the normal client after it.
const ENABLE_TIMEOUT: Duration = Duration::from_ticks(ENABLE_S * 1_000_000);
/// Proc1 must still be waiting when proc0's call ends.
const OPEN_TIMEOUT: Duration = Duration::from_ticks(150_000_000);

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
    let startup_end = Deadline::after(ENABLE_TIMEOUT).unwrap();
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
    enable_startup(&mut sys.pcie, p.irq.IO_BANK0, p.wait_timer, startup_end);

    let mut rx = VALUES.consumer(&mut core);
    loop {
        wake::service_proc0();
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
    let startup_end = Deadline::after(OPEN_TIMEOUT).unwrap();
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
    open_and_run(
        p.link,
        p.irq.IO_BANK0,
        p.wait_timer,
        startup_end,
        p.host_irq,
    )
}

fn enable_startup(
    pcie: &mut Pcie,
    mut irq: rp1::proc0_irq::IO_BANK0,
    mut timer: WaitTimer,
    end: Deadline,
) {
    let mut context = timer.thread_context().unwrap();
    let result = ignored::observed(|| rp1::link::enable(pcie, &mut irq, &mut context, end));
    if result.is_err() {
        wake::park_after_startup_error();
    }
}

impl wake::Link for rp1::link::Proc1Link {
    fn into_parts(self) -> (wake::Ping, wake::Channel, wake::Channel) {
        (self.ping, self.channel, self.dropped)
    }
}

fn open_and_run(
    link: rp1::link::Proc1LinkInit,
    mut irq: rp1::proc1_irq::IO_BANK0,
    mut timer: WaitTimer,
    end: Deadline,
    owner: VectorOwner,
) -> ! {
    let mut context = timer.thread_context().unwrap();
    match link.open_until(&mut irq, &mut context, end) {
        Ok(link) => wake::run(link, owner, &mut context, wake::Plain),
        Err(_) => wake::park_after_startup_error(),
    }
}
