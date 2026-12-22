//! Hardware probe of the PIO dead-man (`rp1_hal::pio::DeadMan`).
//!
//! Proc1 owns PIO: the dead-man SM on GPIO13 and a pulse sampler on GPIO23 (the bench joins
//! them through 1 kΩ). Proc0 runs the platform and holds PRIMASK on request. Linux selects a
//! row by writing `0x444d_00RR` to link+0x3ec8; proc1 clears it, runs the row, logs one
//! `DEADMAN_<ROW>` line on UART0 and writes `0x8000_0000 | pass << 16 | RR` to link+0x3ecc.
#![no_std]
#![no_main]

mod bench;
mod campaign;
mod readback;
mod rows;

use core::sync::atomic::{
    AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};
use rp1_hal::{clocks::Clocks, fugit::MicrosDurationU32, log, pio::PIOExt};
use rp1_rt::{Proc0, Proc1, entry, shared};

rp1_rt::bind!();

const COMMAND: *mut u32 = (rp1_proto::LINK_START + rp1_proto::lab::slot(0x28) as u32) as *mut u32;
const REPLY: *mut u32 = (rp1_proto::LINK_START + rp1_proto::lab::slot(0x2c) as u32) as *mut u32;
const TAG: u32 = 0x444d_0000;
const DONE: u32 = 1 << 31;

/// Proc1 writes `request` and `release`; proc0 writes the rest. Loads and stores only.
pub struct Hold {
    pub request: AtomicU32,
    pub ack: AtomicU32,
    pub release: AtomicU32,
    pub done: AtomicU32,
    pub start: AtomicU32,
    pub end: AtomicU32,
    /// Holds that proc0 ended itself after `HOLD_LIMIT_US` without a release.
    pub expired: AtomicU32,
}

// Each word has a single writer and is accessed with aligned loads and stores.
unsafe impl rp1_proto::SharedSafe for Hold {}

#[shared]
pub static HOLD: Hold = Hold {
    request: AtomicU32::new(0),
    ack: AtomicU32::new(0),
    release: AtomicU32::new(0),
    done: AtomicU32::new(0),
    start: AtomicU32::new(0),
    end: AtomicU32::new(0),
    expired: AtomicU32::new(0),
};

/// Proc0 never holds PRIMASK longer than this, whatever proc1 does.
const HOLD_LIMIT_US: u32 = 2_000;

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let _sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    unsafe {
        REPLY.write_volatile(0);
        COMMAND.write_volatile(0);
    }
    p.proc1.launch(&mut core).unwrap();
    let mut served = 0;
    loop {
        let request = HOLD.request.load(Acquire);
        if request != served {
            served = request;
            let (start, end, released) = rp1_rt::interrupt::__primask_free(|| {
                // Read before the acknowledgement, so it precedes everything proc1 times.
                let start = bench::now_us();
                HOLD.ack.store(request, Release);
                let mut released = false;
                while !released && bench::now_us().wrapping_sub(start) < HOLD_LIMIT_US {
                    released = HOLD.release.load(Acquire) == request;
                }
                (start, bench::now_us(), released)
            });
            if !released {
                HOLD.expired.store(HOLD.expired.load(Relaxed) + 1, Relaxed);
            }
            HOLD.start.store(start, Relaxed);
            HOLD.end.store(end, Relaxed);
            HOLD.done.store(request, Release);
        }
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, MicrosDurationU32::micros(10_000)).unwrap();
    bench::cycles_init();
    let (pio, sms) = p.pio.split_wait(&clocks).unwrap();
    let dead_man = pio.install_dead_man().unwrap();
    let (readback, gpio13) = readback::check(&pio, sms.sm2, sms.sm3, p.pins.gpio13);
    let sampler = pio.install(&bench::sampler()).unwrap();
    let (mut bench, setup) = match bench::Bench::start(
        &dead_man,
        &sampler,
        sms.sm0,
        sms.sm1,
        gpio13,
        p.pins.gpio23,
        &clocks,
    ) {
        Ok(started) => started,
        Err(stage) => {
            log!("DEADMAN_SETUP pass=0 error={stage}\n").ok();
            park()
        }
    };
    let status = setup.execctrl & 0x3f;
    log!(
        "DEADMAN_SETUP pass={} readback={} clk_hz={} token={} bound1={} bound8={} gate_push={} execctrl={:#010x} shiftctrl={:#010x} status={status:#x} sampler_execctrl={:#010x} ctrl13={:#x} pad13={:#x} ctrl23={:#x} pad23={:#x} latched={}\n",
        u8::from(status == 1 && readback),
        u8::from(readback),
        clocks.sys().raw(),
        bench::TOKEN,
        bench::BOUND1,
        bench::BOUND8,
        bench::GATE_PUSH,
        setup.execctrl,
        setup.shiftctrl,
        setup.sampler_execctrl,
        setup.ctrl13,
        setup.pad13,
        setup.ctrl23,
        setup.pad23,
        u8::from(bench.latched()),
    )
    .ok();
    let mut campaign = campaign::Campaign::default();
    loop {
        let command = unsafe { COMMAND.read_volatile() };
        if command & 0xffff_ff00 != TAG {
            core::hint::spin_loop();
            continue;
        }
        unsafe {
            COMMAND.write_volatile(0);
            REPLY.write_volatile(0);
        }
        let row = command & 0xff;
        let result = if row == 0xff {
            let end = campaign.end(bench.forced);
            log!(
                "DEADMAN_END pass={} rows={} passed={} forced={}\n",
                u8::from(end.result.is_ok()),
                end.rows,
                end.passed,
                u8::from(bench.forced),
            )
            .ok();
            end.result
        } else {
            campaign.run(row, || match row {
                1 => rows::trip(&mut bench),
                2 => rows::control(&mut bench),
                3 => rows::primask(&mut bench),
                4 => rows::overrun(&mut bench),
                5 => rows::force(&mut bench),
                6 => rows::rearm_glitch(&mut bench),
                7 => rows::hiz_control(&mut bench),
                8 => rows::dwell(&mut bench),
                9 => rows::release(&mut bench),
                _ => unreachable!(),
            })
        };
        if let Err(stage) = result {
            log!("DEADMAN_ROW_ERROR row={row} error={stage}\n").ok();
        }
        unsafe { REPLY.write_volatile(DONE | u32::from(result.is_ok()) << 16 | row) };
    }
}

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
