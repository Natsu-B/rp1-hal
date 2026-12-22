#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use rp1_hal::timer::Timer;
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

#[cfg(feature = "edges")]
mod edges;
#[cfg(not(feature = "edges"))]
mod scan;

// Unused part of the RP1 link page, below SCMI at link offset 0x17c0.
// Proc1 writes words 1 onward and Linux only reads them. Linux writes the command to the lab
// window.
const COMMAND: usize = rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x28);
const MAIL: usize = 0x2000_c400;

const PIN_COUNT: usize = 28;
// UART0/1 and the live I²C1 bus are protected, including against pad-bias changes.
#[cfg(feature = "edges")]
const ALLOWED: u32 = (1 << 12) | (1 << 13) | (1 << 22) | (1 << 23);
#[cfg(not(feature = "edges"))]
const ALLOWED: u32 = ((1 << PIN_COUNT) - 1) & !0xc00f;
const IO: usize = 0x400d_0004;
const PADS: usize = 0x400f_0004;
const RIO: usize = 0x400e_0000;
// SYS_RIO0 reset clear alias (bit 19). Match the GPIO HAL before using RIO.
const RESET_CLR: usize = 0x4001_7004;
const SYS_RIO0_RESET: u32 = 1 << 19;
const SET: usize = 0x2000;
const CLR: usize = 0x3000;
const RIO_FUNC: u32 = 5;
const OD: u32 = 1 << 7;
const IE: u32 = 1 << 6;
const UP: u32 = 1 << 3;
const DOWN: u32 = 1 << 2;
const SCHMITT: u32 = 1 << 1;
// Drive-strength field 0 means 2 mA, with slow slew.
const INPUT: u32 = OD | IE | SCHMITT;
// The runtime gives each core its own .bss. Only proc1 may park these pins.
static PROC1_SCANNING: AtomicBool = AtomicBool::new(false);

fn read(address: usize) -> u32 {
    unsafe { read_volatile(address as *const u32) }
}

fn write(address: usize, value: u32) {
    unsafe { write_volatile(address as *mut u32, value) }
}

fn barrier() {
    unsafe { core::arch::asm!("dmb sy", options(nostack, preserves_flags)) }
}

fn pad(pin: usize) -> usize {
    PADS + 4 * pin
}

fn ctrl(pin: usize) -> usize {
    IO + 8 * pin
}

fn pins() -> impl Iterator<Item = usize> {
    (0..PIN_COUNT).filter(|pin| ALLOWED & (1 << pin) != 0)
}

fn levels() -> u32 {
    read(RIO + 0xc) & ALLOWED
}

fn set_bias(pull: u32) {
    for pin in pins() {
        write(pad(pin), INPUT | pull);
    }
}

fn now() -> u32 {
    Timer::new().now_32().ticks()
}

fn wait_from(start: u32, us: u32) {
    while now().wrapping_sub(start) < us {}
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let _sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    p.proc1.launch(&mut core).unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

fn configure_inputs() -> [(u32, u32); PIN_COUNT] {
    // These bank accesses are limited to proc1-owned pins. Save the prior
    // mux to park it safely after the scan and use RIO for synchronized samples.
    write(RESET_CLR, SYS_RIO0_RESET);
    PROC1_SCANNING.store(true, Relaxed);
    let mut original = [(0, 0); PIN_COUNT];
    for pin in pins() {
        original[pin] = (read(ctrl(pin)), read(pad(pin)));
        write(pad(pin), INPUT);
    }
    write(RIO + CLR + 4, ALLOWED);
    for pin in pins() {
        write(ctrl(pin), RIO_FUNC);
    }
    barrier();
    original
}

fn park(original: &[(u32, u32); PIN_COUNT]) -> u32 {
    write(RIO + CLR + 4, ALLOWED);
    set_bias(0);
    let mut error = read(RIO + 4) & ALLOWED;
    for pin in pins() {
        let (control, pad_value) = original[pin];
        write(ctrl(pin), control);
        write(pad(pin), (pad_value | OD | IE) & !(UP | DOWN));
        if read(ctrl(pin)) != control || read(pad(pin)) & (OD | UP | DOWN) != OD {
            error |= 1 << pin;
        }
    }
    barrier();
    PROC1_SCANNING.store(false, Relaxed);
    error
}

fn check_bias() -> u32 {
    let mut passed = ALLOWED;
    for _ in 0..4 {
        for (pull, expect_high) in [(UP, true), (DOWN, false)] {
            set_bias(pull);
            wait_from(now(), 3000);
            for _ in 0..8 {
                let sample = levels();
                passed &= if expect_high { sample } else { !sample };
                wait_from(now(), 90);
            }
        }
    }
    passed
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    if PROC1_SCANNING.load(Relaxed) {
        write(RIO + CLR + 4, ALLOWED);
        set_bias(0);
    }
    rp1_rt::status::record_panic(info);
    rp1_rt::status::park()
}
