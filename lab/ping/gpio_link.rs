use crate::rp1;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use embedded_hal::digital::OutputPin;
use rp1_hal::{
    gpio::{Event, Output, Pin, PinIrq},
    timer::Timer,
};
use rp1_rt::interrupt::{self, Priority, Slot};

static SOURCE: Slot<Option<Pin<13, Output>>, 1> = Slot::empty();
static EDGE: Slot<Option<PinIrq<23, 1>>, 1, 2> = Slot::empty();
static DEVICE: Slot<Option<rp1::proc1_irq::I2C1>, 1> = Slot::empty();
static EDGES: AtomicU32 = AtomicU32::new(0);
static PROBING: AtomicBool = AtomicBool::new(false);
static COINCIDENT: AtomicBool = AtomicBool::new(false);
static DEVICE_ACTIVE: AtomicBool = AtomicBool::new(false);
static BELL_START: AtomicU32 = AtomicU32::new(0);
static EDGE_START: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);
static OBSERVED: AtomicU32 = AtomicU32::new(0);

#[path = "commands.rs"]
mod commands;

pub fn init(
    source: Pin<13>,
    input: Pin<23>,
    irq: PinIrq<23, 1>,
    bank: &mut rp1::proc1_irq::IO_BANK0,
    mut device: rp1::proc1_irq::I2C1,
) {
    // GPIO13 and GPIO23 share a bench net. Only GPIO13 drives it.
    let _input = input.into_input();
    assert!(SOURCE.put(source.into_output(false)).is_ok());
    assert!(EDGE.put(irq).is_ok());
    EDGE.with(|irq| {
        irq.clear();
        irq.enable(Event::EdgeHigh);
    });
    match option_env!("RP1_GPIO_LINK_PRIORITY") {
        None | Some("2") => bank.set_slot_priority::<2, _, _>(&EDGE),
        Some("3") => bank.set_slot_priority::<3, _, _>(&EDGE),
        Some("4") => bank.set_slot_priority::<4, _, _>(&EDGE),
        _ => panic!("RP1_GPIO_LINK_PRIORITY must be 2, 3 or 4"),
    }
    device.set_priority(Priority::control::<4>());
    device.enable();
    assert!(DEVICE.put(device).is_ok());
}

fn timer() -> u32 {
    Timer::new().now_32().ticks()
}

#[rp1_rt::interrupt(proc1)]
fn IO_BANK0() {
    let probing = PROBING.load(Relaxed);
    let now = if probing { timer() } else { 0 };
    EDGE.with(|irq| {
        if irq.is_pending() {
            irq.clear();
            let _ = irq.is_pending();
            EDGES.fetch_add(1, Relaxed);
            if probing {
                let elapsed = now.wrapping_sub(EDGE_START.load(Relaxed));
                let bell_elapsed = if COINCIDENT.load(Relaxed) {
                    now.wrapping_sub(BELL_START.load(Relaxed))
                } else {
                    0
                };
                let active = u32::from(DEVICE_ACTIVE.load(Relaxed)) << 16;
                let bell = unsafe { rp1::Doorbell1::new() };
                let acked = u32::from(!bell.is_pending()) << 17;
                OBSERVED.store(
                    elapsed.min(255) | (bell_elapsed.min(255) << 8) | active | acked,
                    Relaxed,
                );
            }
        }
    });
}

#[rp1_rt::interrupt(proc1)]
fn I2C1() {
    DEVICE_ACTIVE.store(true, Relaxed);
    interrupt::free(|_| {
        let bell = unsafe { rp1::Doorbell1::new() };
        if COINCIDENT.load(Relaxed) {
            BELL_START.store(timer(), Relaxed);
            bell.raise();
        }
        SOURCE.with(|pin| {
            EDGE_START.store(timer(), Relaxed);
            pin.set_high().unwrap();
        });
        // Require the physical edge latch and data force together before unmasking.
        while !EDGE.with(|irq| irq.is_pending()).unwrap()
            && timer().wrapping_sub(EDGE_START.load(Relaxed)) < 4
        {}
        PENDING.store(
            EDGE.with(|irq| irq.is_pending()).unwrap()
                && bell.is_pending() == COINCIDENT.load(Relaxed),
            Relaxed,
        );
    });
    let start = timer();
    while timer().wrapping_sub(start) < 20 {}
    DEVICE_ACTIVE.store(false, Relaxed);
}

fn probe(coincident: bool) -> u32 {
    SOURCE.with(|pin| pin.set_low().unwrap());
    let before = EDGES.load(Relaxed);
    OBSERVED.store(u16::MAX.into(), Relaxed);
    PENDING.store(false, Relaxed);
    COINCIDENT.store(coincident, Relaxed);
    PROBING.store(true, Relaxed);
    DEVICE.with(|line| line.pend());
    // Complete the software pend and take the enabled device IRQ before reading its result.
    unsafe { core::arch::asm!("dsb sy", "isb sy", options(nostack, preserves_flags)) };
    PROBING.store(false, Relaxed);
    let pending = u32::from(PENDING.load(Relaxed)) << 18;
    let one_edge = u32::from(EDGES.load(Relaxed).wrapping_sub(before) == 1) << 19;
    let bell = unsafe { rp1::Doorbell1::new() };
    let clear = u32::from(!bell.is_pending() && !EDGE.with(|irq| irq.is_pending()).unwrap()) << 20;
    OBSERVED.load(Relaxed) | pending | one_edge | clear
}

pub fn reply(value: u32) -> u32 {
    match value {
        commands::GPIO_IRQ_COUNT => return EDGES.load(Relaxed),
        commands::GPIO_LATENCY => return probe(false),
        commands::GPIO_COINCIDENT => return probe(true),
        _ => {}
    }
    // The measured RTT batch drives one rising edge per 100 replies.
    if value < 1_000 {
        match value % 100 {
            0 => SOURCE.with(|pin| pin.set_high().unwrap()),
            1 => SOURCE.with(|pin| pin.set_low().unwrap()),
            _ => None,
        };
    }
    value
}
