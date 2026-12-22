//! Cold-boot fixture for vector and terminal delivery, driven through link SRAM and doorbells.
#![no_std]
#![no_main]

use core::primitive::u32;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use rp1_hal::platform::{self, PcieState};
use rp1_proto::{
    LINK_START, barrier,
    wake::{LATCHED_WAKE, mailbox},
};
use rp1_rt::{Proc0, Proc1, entry, interrupt, status, wait_for_event};

rp1_rt::bind!();

const COMMAND: [usize; 2] = [rp1_proto::lab::slot(0x24), rp1_proto::lab::slot(0x28)];
const VECTOR_STATUS: usize = rp1_proto::lab::slot(0x2c);
/// proc1's completion word: the command word's sequence (bits 8..32) and what proc1 did
/// (bits 0..8, `Outcome`), written after the pulse attempt and before a stop parks.
const PROC1_COMPLETION: usize = rp1_proto::lab::slot(0x34);
/// The command number is the low byte of a command word; the host may put a sequence above it.
const COMMAND_MASK: u32 = 0xff;

#[repr(u32)]
#[derive(Clone, Copy)]
enum Outcome {
    /// `pulse_terminals` returned `Ok(true)`: a terminal was published and the vector pulsed.
    TerminalPulsed = 1,
    /// No terminal to deliver; command 4's test pulse returned `Ok`.
    TestPulsed = 2,
    /// No terminal to deliver and no test pulse asked for.
    NoPulse = 3,
    /// A source check or pulse failed (the vector state is 2).
    Failed = 4,
    /// PCIe was not up, so nothing was pulsed.
    PcieDown = 5,
}
// Each core scans once on entry even if a command arrived before its IRQ was enabled.
static COMMAND_PENDING: AtomicBool = AtomicBool::new(true);

fn read(offset: usize) -> u32 {
    let value = unsafe { ((LINK_START as usize + offset) as *const u32).read_volatile() };
    barrier();
    value
}

fn write(offset: usize, value: u32) {
    unsafe { ((LINK_START as usize + offset) as *mut u32).write_volatile(value) };
    barrier();
}

#[interrupt(proc0)]
fn IO_BANK0() {
    COMMAND_PENDING.store(true, Relaxed);
    unsafe { rp1::Doorbell0::new() }.ack_and_signal();
}

#[interrupt(proc1)]
fn IO_BANK0() {
    COMMAND_PENDING.store(true, Relaxed);
    unsafe { rp1::Doorbell1::new() }.ack_and_signal();
}

fn command(core: usize) -> u32 {
    if !COMMAND_PENDING.swap(false, Relaxed) {
        return 0;
    }
    let word = read(COMMAND[core]);
    match word & COMMAND_MASK {
        2 => panic!("link-wake fixture panic"),
        3 => {
            // Configurable UsageFault, taken in the commanded core's thread mode.
            unsafe { core::arch::asm!("udf #0", options(nomem, nostack, noreturn)) }
        }
        _ => word,
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    for offset in [COMMAND[0], COMMAND[1], VECTOR_STATUS, PROC1_COMPLETION] {
        write(offset, 0);
    }
    write(mailbox::OFFERED_CAPS, LATCHED_WAKE);
    write(mailbox::BOOT_EPOCH, read(rp1_proto::status::EPOCH));

    let _platform = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    p.irq.IO_BANK0.enable();
    p.proc1.launch(&mut core).unwrap();
    loop {
        if command(0) & COMMAND_MASK == 1 {
            status::stop(1);
        }
        wait_for_event();
    }
}

#[entry(proc1)]
fn main1(_core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    p.irq.IO_BANK0.enable();
    write(
        VECTOR_STATUS,
        if p.host_irq.ready().is_ok() { 1 } else { 2 },
    );
    loop {
        let word = command(1);
        let command = word & COMMAND_MASK;
        let stop = command == 1;
        if stop {
            status::__record_stop_before_park(1);
        }
        let outcome = if platform::pcie_state() != PcieState::Up {
            Outcome::PcieDown
        } else {
            match p.host_irq.pulse_terminals() {
                Ok(true) => Outcome::TerminalPulsed,
                Ok(false) if command != 4 => Outcome::NoPulse,
                Ok(false) if p.host_irq.pulse().is_ok() => Outcome::TestPulsed,
                _ => Outcome::Failed,
            }
        };
        if matches!(outcome, Outcome::Failed) {
            write(VECTOR_STATUS, 2);
        }
        if command != 0 {
            write(PROC1_COMPLETION, (word & !COMMAND_MASK) | outcome as u32);
        }
        if stop {
            status::stop(1);
        }
        wait_for_event();
    }
}
