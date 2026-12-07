//! Shared parts of the ping lab images. Each image is its own package in a subdirectory, with
//! its declaration in its manifest and its startup and service loop in its `main.rs`:
//!
//! | image | link | measures |
//! |---|---|---|
//! | `ping-startup-probes` | IRQ | the startup probes with managed SPI0 and ADC waits (V7) |
//! | `ping-wake` | IRQ, wake | delayed replies, panic, stop and fault requests, idle time |
//! | `ping-control` | IRQ, wake | `ping-wake` plus the 1 kHz sampler on proc0 |
//! | `ping-control-local` | IRQ, wake | `ping-wake` plus the 1 kHz sampler on the link core |
//! | `ping-wait-api` | IRQ, wake | deadline and lost-notification waits |
//! | `ping-gpio-link` | IRQ | a GPIO edge IRQ beside the link doorbell |
//! | `ping-custom-link` | IRQ | the link with custom doorbell handlers |
//! | `ping-poll` | polled endpoints | delayed replies over polled endpoints |
//! | `ping-baseline-irq` | IRQ | the idle/wake baseline |
//! | `ping-baseline-poll` | polled endpoints | the same baseline, polled |
//!
//! Every image runs the same startup probes: `.bss` and DSRAM on both cores, SPI0 on proc0,
//! ADC and I2C1 on proc1, and the cross-core queue.
#![no_std]

// Before the modules, so that they see `log!`.
macro_rules! log {
    ($($arg:tt)*) => { $crate::__ping_firmware_log(::core::format_args!($($arg)*)) };
}

pub mod baseline;
pub mod control;
pub mod heartbeat;
pub mod poll;
pub mod wake;

use core::sync::atomic::{AtomicU32, Ordering};
use embedded_hal::spi::{Operation, SpiDevice};
use rp1_hal::gpio::Pin;
use rp1_rt::{Proc0, isram, shared, sync::Spsc};

unsafe extern "Rust" {
    /// The image's UART0 log (`rp1::log::write`), defined by [`log_sink!`].
    safe fn __ping_firmware_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result;
}

/// Define the log that this crate writes through: the image's generated `rp1::log::write`.
#[macro_export]
macro_rules! log_sink {
    () => {
        #[unsafe(no_mangle)]
        fn __ping_firmware_log(args: ::core::fmt::Arguments<'_>) -> ::core::fmt::Result {
            rp1::log::write(args)
        }
    };
}

/// Proc1 pushes one value; proc0 logs it.
#[shared]
pub static VALUES: Spsc<u32, 8> = Spsc::new();
#[rp1_rt::proc0]
static LOCAL: core::cell::Cell<u32> = core::cell::Cell::new(0);
static PRIVATE: AtomicU32 = AtomicU32::new(7);
/// Zero-initialised, so it lands in .bss. Each core zeroes its own DSRAM copy at startup;
/// reading it before any write checks that, and the store keeps it non-constant.
static BSS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
fn bss_check(marker: u32) -> u32 {
    let mut seen = 0;
    for word in &BSS {
        seen |= word.load(Ordering::Relaxed);
        word.store(marker, Ordering::Relaxed);
    }
    seen
}

/// Proc0's DSRAM probes: its private copy of the counter, `.bss`, and a proc0-local static.
pub fn proc0_ready(core: &Proc0) {
    let private = PRIVATE.fetch_add(1, Ordering::Relaxed);
    let bss = bss_check(0xb55_0000 | private);
    log!("proc0 ready private={} bss=0x{:x}\n", private, bss).unwrap();
    LOCAL.get(core).set(1);
}

/// Proc1's DSRAM probes: its private copy of the counter and `.bss`.
pub fn proc1_ready() {
    let private = PRIVATE.fetch_add(1, Ordering::Relaxed);
    let bss = bss_check(0xb55_1000 | private);
    log!("proc1 ready private={} bss=0x{:x}\n", private, bss).unwrap();
}

/// Read the JEDEC ID of the device on SPI0 (GPIO8 chip select) and log it.
pub fn probe_spi0(frequency: u32, spi: impl rp1_hal::spi::Bus<u8>, cs: Pin<8>) {
    let mut device = rp1_hal::spi::Device::new(spi, cs);
    let mut id = [0u8; 2];
    device
        .transaction(&mut [Operation::Write(&[0x9f]), Operation::Read(&mut id)])
        .unwrap();
    log!("proc0 spi0 {frequency} Hz id={id:x?}\n").unwrap();
}

#[isram]
pub fn increment(value: u32) -> u32 {
    value.wrapping_add(1)
}

/// Relay the other core's terminal status to Linux. The next event retries a failed pulse;
/// only the first failure is logged.
#[rp1_rt::cold]
pub fn relay_terminals(owner: &mut rp1_link::notify::VectorOwner, logged: &mut bool) {
    if let Err(error) = owner.pulse_terminals()
        && !*logged
    {
        *logged = true;
        let _ = log!("terminal IRQ failed: {error:?}\n");
    }
}
