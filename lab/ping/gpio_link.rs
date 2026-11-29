use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use embedded_hal::digital::OutputPin;
use rp1_hal::gpio::{Event, Output, Pin, PinIrq};
use rp1_rt::{interrupt, interrupt::Slot};

static SOURCE: Slot<Option<Pin<13, Output>>, 1> = Slot::empty();
static EDGE: Slot<Option<PinIrq<23, 1>>, 1> = Slot::empty();
static EDGES: AtomicU32 = AtomicU32::new(0);

pub fn init(source: Pin<13>, input: Pin<23>, irq: PinIrq<23, 1>) {
    // GPIO13 and GPIO23 share a bench net. Only GPIO13 drives it.
    let _input = input.into_input();
    let source = source.into_output(false);
    assert!(SOURCE.put(source).is_ok());
    assert!(EDGE.put(irq).is_ok());
    EDGE.with(|irq| {
        irq.clear();
        irq.enable(Event::EdgeHigh);
    });
}

#[interrupt(proc1)]
fn IO_BANK0() {
    EDGE.with(|irq| {
        if irq.is_pending() {
            irq.clear();
            let _ = irq.is_pending();
            EDGES.fetch_add(1, Relaxed);
        }
    });
}

#[path = "commands.rs"]
mod commands;

pub fn reply(value: u32) -> u32 {
    if value == commands::GPIO_IRQ_COUNT {
        return EDGES.load(Relaxed);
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
