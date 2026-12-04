//! Proc0's local GPIO22 and doorbell proofs on the proc1-link image.
use crate::proof::{self, Entries, expect, mark, settle, wait};
use crate::rp1;
use rp1_hal::gpio::PinIrq;
use rp1_rt::{
    interrupt,
    interrupt::{Line, SharedDoorbell, Slot},
};

static PIN: Slot<Option<PinIrq<22, 0>>, 0> = Slot::empty();
static BELL: Slot<Option<rp1::Doorbell0>, 0> = Slot::empty();
static GPIO: Entries = Entries::new();
static BELL_ENTRIES: Entries = Entries::new();

#[interrupt(proc0)]
fn IO_BANK0() {
    PIN.with(|pin| {
        if pin.is_forced() {
            pin.unforce();
            pin.is_forced();
            GPIO.enter(0);
        }
    });
    if let Some(bell) = BELL.with(|bell| *bell)
        && bell.is_pending()
    {
        bell.ack_and_signal();
        BELL_ENTRIES.enter(0);
    }
}

pub fn run_local(
    doorbell: rp1::Doorbell0,
    mut irq: rp1::Proc0Irq,
    idle: &mut dyn FnMut(),
) -> rp1::proc0_irq::IO_BANK0 {
    proof::intf_only(&mut irq.gpio22, &mut irq.IO_BANK0, idle);
    PIN.put(irq.gpio22).ok().unwrap();
    forced_pin(&mut irq.IO_BANK0, idle);
    BELL.put(doorbell).ok().unwrap();
    proof::doorbell_test(doorbell, &BELL_ENTRIES, &mut irq.IO_BANK0, idle);

    irq.IO_BANK0.enable();
    irq.IO_BANK0
}

/// `IRQ_P0_GPIO22`: proc0's IO_BANK0 handler, entered 100 times by `PinIrq::force`. The pin
/// itself is left as it is: a forced interrupt does not depend on the pad.
fn forced_pin(line: &mut Line<0, SharedDoorbell>, idle: &mut dyn FnMut()) {
    GPIO.reset();
    line.unpend();
    let pre = line.is_pending();
    line.enable();
    for n in 1..=100 {
        PIN.with(|pin| pin.force());
        if !wait(|| GPIO.count() >= n, 1000, idle) {
            break;
        }
    }
    settle(1000, idle);
    line.disable();
    PIN.with(|pin| pin.unforce());
    line.unpend();
    let (n, ipsr, post) = (GPIO.count(), GPIO.ipsr(), line.is_pending());
    mark!(
        "IRQ_P0_GPIO22 n={} ipsr={} pre_pending={} post_pending={}",
        n,
        ipsr,
        pre as u32,
        post as u32
    );
    expect(n == 100 && ipsr == 16 && !pre && !post, "p0_gpio22");
}

/// The last lines of the proof, once proc1 has sent its figures.
pub fn finish(p0_stack_free: u32, p1: &crate::proc1::Report) {
    let p0_unhandled = interrupt::unhandled().map_or(0, |(_, count)| count);
    let p0_masked = crate::cs_stats::max_us();
    mark!(
        "IRQ_XCORE p0_seen_27={} p1_seen_26={}",
        proof::wrong_core(),
        p1.wrong_core
    );
    mark!("IRQ_UNHANDLED p0={} p1={}", p0_unhandled, p1.unhandled);
    mark!(
        "IRQ_STACK p0_free={} p1_free={} p0_size={} p1_size={}",
        p0_stack_free,
        p1.stack_free,
        crate::stack::declared(0),
        crate::stack::declared(1)
    );
    mark!(
        "IRQ_MASKED p0_max_us={} p1_max_us={}",
        p0_masked,
        p1.masked_us
    );
    expect(proof::wrong_core() == 0 && p1.wrong_core == 0, "xcore");
    // proc1's one unhandled interrupt is the IRQ_DEFAULT item.
    expect(p0_unhandled == 0 && p1.unhandled == 1, "unhandled");
    expect(
        p0_stack_free >= proof::MIN_STACK_FREE && p1.stack_free >= proof::MIN_STACK_FREE,
        "stack",
    );
    expect(
        p0_masked <= proof::MAX_MASKED_US && p1.masked_us <= proof::MAX_MASKED_US,
        "masked",
    );
    if proof::fails() == 0 && p1.fails == 0 {
        mark!("IRQ_PROOF_PASS");
    } else {
        mark!(
            "IRQ_PROOF_FAIL summary p0_fails={} p1_fails={}",
            proof::fails(),
            p1.fails
        );
    }
}
