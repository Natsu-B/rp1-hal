//! Stale PWM commands at a safety release (README.md). proc0 is the monitor and the row
//! engine's deadline and cleanup service (`monitor.rs`); proc1 owns the outputs, runs the rows
//! and the PIO recorder and prints every record (`owner.rs`). `verify.py` judges the boot.
#![no_std]
#![no_main]

mod monitor;
mod out;
mod owner;

use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    p.proc1.launch(&mut core).unwrap();
    monitor::run(p.safety)
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks =
        rp1_hal::clocks::Clocks::wait_from_proc0(&core, rp1_hal::fugit::ExtU32::millis(10))
            .unwrap();
    owner::run(p, &clocks)
}

/// TIMER µs, low word.
fn now32() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

fn reg(address: usize) -> u32 {
    // SAFETY: a read of a status or configuration register.
    unsafe { (address as *const u32).read_volatile() }
}

const CTRL: usize = 0x400d_0004;
const PAD: usize = 0x400f_0004;
const RIO_SYNC_IN: usize = 0x400e_000c;
const RIO_OE: usize = 0x400e_0004;
const FUNCSEL: u32 = 0x1f;
/// The gate's safe-low CTRL: OUTOVER = 2 (low), OEOVER = 3 (enable), plus the function.
const SAFE_LOW: u32 = 2 << 12 | 3 << 14;
const PAD_OD: u32 = 1 << 7;

fn ctrl(gpio: usize) -> u32 {
    reg(CTRL + 8 * gpio)
}
fn pad(gpio: usize) -> u32 {
    reg(PAD + 4 * gpio)
}

/// GPIO12 and GPIO13 hold the gate's FORCE. Checked masks: CTRL exactly OUTOVER = 2 and
/// OEOVER = 3 with every other bit clear except FUNCSEL[4:0] (the overrides act after the
/// function mux, so the function does not change the driven level); PAD only OD (bit 7) clear,
/// the output enable (drive, slew, pulls and IE do not change a driven low).
fn outputs_forced() -> bool {
    [12, 13]
        .iter()
        .all(|&g| ctrl(g) & !FUNCSEL == SAFE_LOW && pad(g) & PAD_OD == 0)
}

/// GPIO22 and GPIO23 both low at the synchronizers.
fn inputs_low() -> bool {
    reg(RIO_SYNC_IN) & (3 << 22) == 0
}
