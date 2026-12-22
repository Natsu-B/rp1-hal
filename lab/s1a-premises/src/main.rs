//! S1a premises: two hardware premises of the safety outputs, before S1a starts.
//!
//! - **P1** (`tick`): the SysTick exception of A1 (`systick = true`) on both cores: the period,
//!   priority 2 against priorities 0..7 and PRIMASK, `stop()`, a pending tick across a warm
//!   restart of proc1.
//! - **P2** (`order`): the store-order premise of the gate model (docs/protocol.md §11): litmus
//!   rows on GPIO12's CTRL / PADS words and shared SRAM words, both directions, phase swept,
//!   with controls (barrier omitted) and detector rows (program order swapped).
//!
//! Linux selects a row group by writing `0x5331_00RR` to link+0x3ec8: 1 = P1 on proc0, 2 = P1 on
//! proc1, 3 = P2, 4 = the warm restart (proc1), 255 = end. proc0 clears it, runs the group (or
//! hands it to proc1), logs its lines on UART0 and writes `0x8000_0000 | flagged << 17 |
//! completed << 16 | RR` to
//! link+0x3ecc. The verifier (`verify.py`) judges the lines, not the reply.
#![no_std]
#![no_main]

mod order;
mod regs;
mod roles;
mod tick;

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use regs::*;
use rp1_hal::{clocks::Clocks, fugit::MicrosDurationU32, log};
use rp1_rt::{Proc0, Proc1, entry, interrupt, shared};

rp1_rt::bind!();

const COMMAND: usize = rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x28);
const REPLY: usize = rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x2c);
const TAG: u32 = 0x5331_0000;
const DONE: u32 = 1 << 31;

const OP_TICK: u32 = 1;
const OP_ORDER: u32 = 2;
const OP_WARM: u32 = 3;

/// proc0 writes `request` (`seq << 8 | op`); proc1 writes `done` (`seq`) and `result`.
pub struct Mailbox {
    request: AtomicU32,
    done: AtomicU32,
    result: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
static MAILBOX: Mailbox = Mailbox {
    request: AtomicU32::new(0),
    done: AtomicU32::new(0),
    result: AtomicU32::new(0),
};

const ARMED: u32 = 0x5741_524d;
const RESTARTED: u32 = 0x5741_5244;
/// The warm restart of proc1. `ticks` is written by proc1's SysTick handler only, the rest by
/// proc1's thread; it lives in shared SRAM because proc1's startup zeroes its DSRAM.
pub struct Warm {
    state: AtomicU32,
    seq: AtomicU32,
    ticks: AtomicU32,
    before: AtomicU32,
}
unsafe impl rp1_proto::SharedSafe for Warm {}
#[shared]
static WARM: Warm = Warm {
    state: AtomicU32::new(0),
    seq: AtomicU32::new(0),
    ticks: AtomicU32::new(0),
    before: AtomicU32::new(0),
};

unsafe extern "C" {
    /// proc1's reset handler (rp1-rt startup): the warm restart enters it by a branch.
    fn __rp1_reset1() -> !;
}

#[interrupt(proc0)]
fn SysTick() {
    tick::on_tick();
}

#[interrupt(proc1)]
fn SysTick() {
    tick::on_tick();
    WARM.ticks.store(WARM.ticks.load(Relaxed) + 1, Relaxed);
}

#[interrupt(proc0)]
fn TIMER_0() {
    tick::on_spinner();
}

#[interrupt(proc1)]
fn TIMER_1() {
    tick::on_spinner();
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let clocks = sys.clocks;
    // GPIO22 (loopback partner of GPIO12) stays an input; GPIO12 starts as an input too.
    let _gpio22 = p.pins.gpio22.into_input();
    let _gpio12 = p.pins.gpio12.into_input();
    write(CTRL12, order::NEUTRAL);
    write(PAD12, order::PAD_NEUTRAL);
    write(COMMAND, 0);
    write(REPLY, 0);
    p.proc1.launch(&mut core).unwrap();
    // The alarm is never armed: its line is only pended by software (the P1 spinner).
    let mut alarm = p.TIMER_ALARM0;
    alarm.cancel();
    alarm.disable_interrupt();
    alarm.clear_interrupt();
    let mut line = p.irq.TIMER_0.into_line();
    log!(
        "S1P_START core=0 clk_hz={} uart_hz={} ctrl22={:#x}\n",
        clocks.sys().raw(),
        clocks.uart().raw(),
        read(CTRL22)
    )
    .ok();
    let mut seq = 0u32;
    let (mut groups, mut completed, mut flagged) = (0u32, 0u32, 0u32);
    loop {
        let command = read(COMMAND);
        if command & 0xffff_ff00 != TAG {
            core::hint::spin_loop();
            continue;
        }
        write(COMMAND, 0);
        write(REPLY, 0);
        let row = command & 0xff;
        // The reply: (the group ran to its end, it flagged something). Neither is a verdict:
        // verify.py judges the lines.
        let (done, flag) = match row {
            1 => {
                let g = tick::group(&mut p.systick, &mut line, &clocks);
                (true, g.rows != g.passed)
            }
            2 => {
                seq += 1;
                proc1(seq, OP_TICK, 60_000_000)
            }
            3 => {
                seq += 1;
                MAILBOX.request.store(seq << 8 | OP_ORDER, Relaxed);
                rp1_rt::send_event();
                let o = order::coordinate(seq);
                let follower = wait_proc1(seq, 5_000_000).is_some();
                (o.completed && follower, o.flagged)
            }
            4 => {
                log!("S1P_TICK_WARM core=0 result=NOT_RUN reason=restarting_proc0_restarts_the_SCMI_provider_and_the_link\n").ok();
                seq += 1;
                proc1(seq, OP_WARM, 5_000_000)
            }
            0xff => {
                log!("S1P_END groups={groups} completed={completed} flagged={flagged}\n").ok();
                (true, false)
            }
            _ => (false, false),
        };
        if row != 0xff {
            groups += 1;
            completed += u32::from(done);
            flagged += u32::from(flag);
        }
        write(
            REPLY,
            DONE | u32::from(done) << 16 | u32::from(flag) << 17 | row,
        );
    }
}

/// proc1's result word: bit 0 the group ran to its end, bit 1 it flagged something.
const COMPLETED: u32 = 1;
const FLAGGED: u32 = 2;

/// Hand `op` to proc1 and wait for its result: (completed, flagged).
fn proc1(seq: u32, op: u32, limit_us: u32) -> (bool, bool) {
    MAILBOX.request.store(seq << 8 | op, Relaxed);
    rp1_rt::send_event();
    match wait_proc1(seq, limit_us) {
        Some(r) => (r & COMPLETED != 0, r & FLAGGED != 0),
        None => (false, false),
    }
}

fn wait_proc1(seq: u32, limit_us: u32) -> Option<u32> {
    let start = now_us();
    while MAILBOX.done.load(Relaxed) != seq {
        if now_us().wrapping_sub(start) > limit_us {
            log!("S1P_PROC1_TIMEOUT seq={seq}\n").ok();
            return None;
        }
    }
    Some(MAILBOX.result.load(Relaxed))
}

#[entry(proc1)]
fn main1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    if WARM.state.load(Relaxed) == ARMED {
        after_restart();
    }
    let clocks = Clocks::wait_from_proc0(&core, MicrosDurationU32::micros(1_000_000)).unwrap();
    let mut alarm = p.TIMER_ALARM1;
    alarm.cancel();
    alarm.disable_interrupt();
    alarm.clear_interrupt();
    let mut line = p.irq.TIMER_1.into_line();
    let mut served = MAILBOX.request.load(Relaxed) >> 8;
    loop {
        let request = MAILBOX.request.load(Relaxed);
        let seq = request >> 8;
        if seq == served {
            core::hint::spin_loop();
            continue;
        }
        served = seq;
        let result = match request & 0xff {
            OP_TICK => {
                let g = tick::group(&mut p.systick, &mut line, &clocks);
                COMPLETED | if g.rows == g.passed { 0 } else { FLAGGED }
            }
            OP_ORDER => {
                order::follow(seq);
                COMPLETED
            }
            OP_WARM => warm(seq, &mut p.systick, &clocks),
            _ => 0,
        };
        MAILBOX.result.store(result, Relaxed);
        dsb();
        MAILBOX.done.store(seq, Relaxed);
    }
}

/// P1-WARM on proc1: the control, then a branch to proc1's reset handler with SysTick running
/// and pending under PRIMASK. Returns only if the restart could not be set up.
fn warm(seq: u32, systick: &mut rp1_hal::systick::SysTick<1>, clocks: &Clocks) -> u32 {
    let control = tick::warm_control(systick);
    log!("S1P_TICK_WARM_ARM core=1 control={}\n", u8::from(control)).ok();
    if !control {
        return COMPLETED | FLAGGED;
    }
    WARM.seq.store(seq, Relaxed);
    if !tick::leave_pending(systick, clocks) {
        unmask();
        log!("S1P_TICK_WARM core=1 fw=0 error=not_pending\n").ok();
        return COMPLETED | FLAGGED;
    }
    WARM.before.store(WARM.ticks.load(Relaxed), Relaxed);
    WARM.state.store(ARMED, Relaxed);
    dsb();
    unsafe { __rp1_reset1() }
}

/// The first thing proc1 does after the warm restart: was the tick left by the previous run
/// taken, is SysTick stopped and not pending, and does none run for 1 ms (10 periods).
fn after_restart() {
    let csr = read(SYST_CSR) & 0b111;
    let pending = read(ICSR) & PENDSTSET != 0;
    let before = WARM.before.load(Relaxed);
    let at_entry = WARM.ticks.load(Relaxed);
    wait_us(1_000);
    let after = WARM.ticks.load(Relaxed);
    let pass = csr == 0 && !pending && at_entry == before && after == before;
    WARM.state.store(RESTARTED, Relaxed);
    log!(
        "S1P_TICK_WARM core=1 fw={} csr={csr:#x} pending={} before={before} at_entry={at_entry} after={after}\n",
        u8::from(pass),
        u8::from(pending)
    )
    .ok();
    let seq = WARM.seq.load(Relaxed);
    MAILBOX
        .result
        .store(COMPLETED | if pass { 0 } else { FLAGGED }, Relaxed);
    dsb();
    MAILBOX.done.store(seq, Relaxed);
}
