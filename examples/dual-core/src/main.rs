#![no_std]
#![no_main]
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    log,
};
#[cfg(any(legacy_irq, irq_default))]
use rp1_link::Progress;
use rp1_rt::{Proc0, Proc1, entry, isram, shared, sync::Spsc};
rp1_rt::bind!();

#[shared]
static VALUES: Spsc<u32, 8> = Spsc::new();
#[rp1_rt::proc0]
static LOCAL: core::cell::Cell<u32> = core::cell::Cell::new(0);
static PRIVATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(7);
/// Zero-initialised, so it lands in .bss. Each core zeroes its own DSRAM copy at startup;
/// reading it before any write checks that (review #10), and the store keeps it non-constant.
static BSS: [core::sync::atomic::AtomicU32; 4] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 4];
fn bss_check(marker: u32) -> u32 {
    let mut seen = 0;
    for word in &BSS {
        seen |= word.load(core::sync::atomic::Ordering::Relaxed);
        word.store(marker, core::sync::atomic::Ordering::Relaxed);
    }
    seen
}

type Ping = u32;
type Pong = u32;
type Nonce = u32;

#[cfg(feature = "gpio-link-test")]
#[path = "../../../lab/ping/gpio_link.rs"]
mod gpio_link;

#[cfg(feature = "custom-link-test")]
#[path = "../../../lab/ping/custom_link.rs"]
mod custom_link;

#[cfg(feature = "baseline-irq")]
#[path = "../../../lab/ping/baseline_firmware.rs"]
mod baseline_firmware;

#[cfg(feature = "ping-test")]
#[path = "../../../lab/ping/firmware.rs"]
mod ping_test;

#[cfg(not(any(
    feature = "ping-control",
    feature = "ping-control-local",
    feature = "ping-wait-api"
)))]
mod heartbeat;

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    #[cfg(any(managed_startup, not(irq_link)))]
    let mut p = p;
    // Clocks (200 MHz clk_sys), Linux's blocks, the log, the PCIe endpoint (waits for Linux's
    // probe, about 3 s after RP1 starts) and the SCMI clock server.
    let mut sys = match rp1::platform::init(&mut core, p.platform) {
        Ok(sys) => sys,
        Err(_) => {
            let _ = log!("PLAT_INIT ok=0\n");
            panic!("platform init failed");
        }
    };
    #[cfg(all(irq_link, feature = "ping-test"))]
    let startup_end = rp1_hal::timer::Deadline::after(10.secs()).unwrap();
    log!("PLAT_INIT ok=1 {}\n", sys.report).unwrap();
    let private = PRIVATE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let bss = bss_check(0xb55_0000 | private);
    log!("proc0 ready private={} bss=0x{:x}\n", private, bss).unwrap();
    LOCAL.get(&core).set(1);
    let mut bus = p
        .spi0
        .init(
            &sys.clocks,
            rp1_hal::spi::Config::new(10.MHz(), embedded_hal::spi::MODE_0),
        )
        .unwrap();
    let frequency = bus.frequency().raw();
    #[cfg(managed_startup)]
    let spi = bus.blocking(&mut p.wait_timer);
    #[cfg(not(managed_startup))]
    let spi = bus.polling();
    let mut device = rp1_hal::spi::Device::new(spi, p.pins.gpio8);
    let mut id = [0u8; 2];
    use embedded_hal::spi::{Operation, SpiDevice};
    device
        .transaction(&mut [Operation::Write(&[0x9f]), Operation::Read(&mut id)])
        .unwrap();
    log!("proc0 spi0 {frequency} Hz id={id:x?}\n").unwrap();
    #[cfg(not(any(
        feature = "ping-control",
        feature = "ping-control-local",
        feature = "ping-wait-api"
    )))]
    let mut heartbeat = heartbeat::Heartbeat::start(p.TIMER_ALARM0, p.irq.TIMER_0);
    p.proc1.launch(&mut core).unwrap();
    #[cfg(all(irq_link, feature = "ping-test"))]
    {
        ping_test::enable_startup(&mut sys.pcie, p.irq.IO_BANK0, p.wait_timer, startup_end);
        #[cfg(feature = "ping-control")]
        ping_test::control::start(p.TIMER_ALARM0, &mut { p.irq.TIMER_0 });
    }
    #[cfg(irq_default)]
    {
        let mut irq = p.irq.IO_BANK0;
        rp1::link::enable_on_request(&mut sys.pcie, &mut irq, 10.secs())
            .expect("SHM enable failed");
    }
    #[cfg(not(irq_link))]
    enable_legacy_link(&mut sys.pcie, &mut p.wait_timer);

    let mut rx = VALUES.consumer(&mut core);
    #[cfg(feature = "ping-poll")]
    let mut channel = Some(p.link.open().expect("channel open failed").channel);
    loop {
        #[cfg(all(irq_link, feature = "ping-test"))]
        ping_test::service_proc0();
        #[cfg(feature = "ping-poll")]
        if let Some(endpoint) = channel.as_mut()
            && let Err(error) = endpoint.respond(1, |nonce| nonce)
        {
            let _ = log!("channel stopped: {error}\n");
            channel = None;
        }
        #[cfg(not(any(
            feature = "ping-control",
            feature = "ping-control-local",
            feature = "ping-wait-api"
        )))]
        heartbeat.report();
        if let Some(value) = rx.pop() {
            log!("proc0 received {}\n", value).unwrap();
        }
        #[cfg(not(feature = "ping-poll"))]
        rp1_rt::wait_for_event();
    }
}

#[cfg(not(irq_link))]
fn enable_legacy_link(pcie: &mut rp1_hal::platform::Pcie, timer: &mut rp1_hal::timer::WaitTimer) {
    use rp1_hal::{
        platform::{PcieState, pcie_state},
        timer::{Deadline, Error},
    };
    loop {
        let end = Deadline::after(10.millis()).unwrap();
        match timer.wait_until(end, || match rp1::link::try_enable(pcie) {
            Err(rp1_link::EnableError::NotRequested) => {
                let state = pcie_state();
                (state != PcieState::Up).then_some(Err(rp1_link::EnableError::Detector(state)))
            }
            outcome => Some(outcome),
        }) {
            Ok(outcome) => {
                outcome.expect("SHM enable failed");
                return;
            }
            Err(Error::Timeout) => {}
            Err(error) => panic!("startup timer failed: {error:?}"),
        }
    }
}

#[entry(proc1)]
fn main1(mut core: Proc1, p: rp1::Proc1Resources) -> ! {
    #[cfg(managed_startup)]
    let mut p = p;
    #[cfg(all(irq_link, feature = "ping-test"))]
    let startup_end = rp1_hal::timer::Deadline::after(10.secs()).unwrap();
    let private = PRIVATE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let bss = bss_check(0xb55_1000 | private);
    log!("proc1 ready private={} bss=0x{:x}\n", private, bss).unwrap();
    // ADC and I2C1 are declared on proc1: their drivers take the Clocks that proc0's
    // platform init published (proc0 launches proc1 only after that, so no wait).
    let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    let mut adc = p.adc.init(&clocks).unwrap();
    #[cfg(managed_startup)]
    let temperature = adc.blocking(&mut p.wait_timer).read_temperature().unwrap();
    #[cfg(not(managed_startup))]
    let temperature = adc.read_temperature_polling().unwrap();
    log!("proc1 temp_mc={temperature}\n").unwrap();
    let _i2c = p.i2c1.init(&clocks, rp1_hal::i2c::Speed::Standard).unwrap();
    let mut tx = VALUES.producer(&mut core);
    tx.push(increment(core::hint::black_box(41))).unwrap();
    #[cfg(legacy_irq)]
    let link = {
        let mut irq = p.irq.IO_BANK0;
        p.link.open(&mut irq).expect("link open failed")
    };
    #[cfg(feature = "ping-poll")]
    let link = p.link.open().expect("link open failed");
    #[cfg(feature = "ping-control-local")]
    ping_test::control::start(p.TIMER_ALARM0, &mut { p.irq.TIMER_0 });
    #[cfg(all(irq_link, feature = "ping-test"))]
    ping_test::open_and_run(
        p.link,
        p.irq.IO_BANK0,
        p.wait_timer,
        startup_end,
        p.host_irq,
    );
    #[cfg(irq_default)]
    {
        #[cfg(not(feature = "baseline-poll"))]
        let mut irq = p.irq.IO_BANK0;
        #[cfg(feature = "gpio-link-test")]
        gpio_link::init(
            p.pins.gpio13,
            p.pins.gpio23,
            p.irq.gpio23,
            &mut irq,
            p.irq.I2C1,
        );
        #[cfg(not(feature = "baseline-poll"))]
        let link = p.link.open(&mut irq).expect("link open failed");
        #[cfg(feature = "baseline-poll")]
        let link = p.link.open().expect("link open failed");
        run_irq_link(
            link,
            p.host_irq,
            #[cfg(feature = "baseline-irq")]
            baseline_firmware::Probe::new(p.wait_timer),
        )
    }
    #[cfg(not(irq_link))]
    run_link(link)
}

#[cfg(irq_default)]
#[isram]
fn run_irq_link(
    link: rp1::link::Proc1Link,
    mut owner: rp1_link::notify::VectorOwner,
    #[cfg(feature = "baseline-irq")] mut probe: baseline_firmware::Probe,
) -> ! {
    let mut ping = link.ping;
    let mut channel = link.channel;
    let mut pulse_error_logged = false;
    loop {
        let rpc = ping
            .serve(8, |value| {
                #[cfg(feature = "gpio-link-test")]
                let value = gpio_link::reply(value);
                #[cfg(feature = "baseline-irq")]
                probe.reply("rpc", value);
                value
            })
            .expect("ping serve failed");
        let echo = channel
            .respond(8, |value| {
                #[cfg(feature = "baseline-irq")]
                probe.reply("channel", value);
                value
            })
            .expect("channel serve failed");
        #[cfg(feature = "baseline-irq")]
        probe.report();
        // Relay the other core's terminal status. The next event retries a failed pulse.
        relay_terminals(&mut owner, &mut pulse_error_logged);
        // Both endpoints share the doorbell. Arm both before sleeping.
        if rpc == Progress::Idle && echo == Progress::Idle && !cfg!(feature = "baseline-poll") {
            #[cfg(feature = "baseline-irq")]
            probe.sleep();
            #[cfg(not(feature = "baseline-irq"))]
            rp1_rt::wait_for_event();
        }
    }
}

#[cfg(irq_default)]
#[rp1_rt::cold]
fn relay_terminals(owner: &mut rp1_link::notify::VectorOwner, logged: &mut bool) {
    if let Err(error) = owner.pulse_terminals()
        && !*logged
    {
        *logged = true;
        let _ = log!("terminal IRQ failed: {error:?}\n");
    }
}

#[cfg(not(irq_link))]
fn run_link(link: rp1::link::Proc1Link) -> ! {
    let mut ping = link.ping;
    #[cfg(not(feature = "ping-poll"))]
    let mut channel = Some(link.channel);
    #[cfg(feature = "ping-test")]
    let mut probe = ping_test::Probe::new();
    loop {
        let progress = ping
            .serve(8, |value| {
                #[cfg(feature = "ping-test")]
                let value = probe.reply(value);
                value
            })
            .expect("ping serve failed");
        #[cfg(not(feature = "ping-poll"))]
        {
            if let Some(endpoint) = channel.as_mut() {
                match endpoint.respond(8, |nonce| nonce) {
                    Ok(Progress::More) => continue,
                    Ok(Progress::Idle) => {}
                    Err(error) => {
                        let _ = log!("channel stopped: {error}\n");
                        channel = None;
                    }
                }
            }
            // Both endpoints share the doorbell. Check both before going to sleep.
            if progress == Progress::Idle {
                rp1_rt::wait_for_event();
            }
        }
        #[cfg(feature = "ping-poll")]
        let _ = progress;
    }
}

#[isram]
fn increment(value: u32) -> u32 {
    value.wrapping_add(1)
}
