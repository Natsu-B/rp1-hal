//! Design §5.2 / decision H: the owner's `Safe` in a slot of its core, driven from an interrupt,
//! with the thread beating as its own progress source.
include!("../safety_generated.inc");
use rp1_hal::{
    clocks::Clocks,
    pwm::{Config, DutyTicks},
    safety::{GpioOutput, Phase, PinState, PwmOutput, SafeSlot},
};

type Outputs = (PwmOutput<0, 0>, GpioOutput<7, true>);
static SAFE: SafeSlot<Outputs, 1> = SafeSlot::new();

#[rp1_rt::interrupt(proc1)]
fn TIMER_0() {
    SAFE.try_with(|safe| match safe.service() {
        Phase::Offered => safe.arm_local(),
        Phase::Armed => {
            let _ = safe.drive_local(|| (DutyTicks::new(2_500), PinState::Low));
        }
        _ => {}
    });
}

#[allow(dead_code)]
fn main1(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let thread = p.safety.thread;
    let pwm = p.pwm0.init(clocks).unwrap();
    let safe = p
        .safety
        .gpio12(pwm.channel0, Config::from_ticks(5_000))
        .unwrap()
        .gpio7()
        .unwrap();
    let _ = SAFE.put(safe);
    loop {
        thread.beat();
    }
}

fn main() {}
