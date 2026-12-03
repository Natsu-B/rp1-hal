//! The most outputs a declaration may have (rp1-build refuses a fifth): one `Safe` of four.
include!("../safety_generated_four.inc");
use rp1_hal::{
    clocks::Clocks,
    pwm::{Config, DutyTicks},
    safety::{Phase, PinState},
};

#[allow(dead_code)]
fn main1(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let pwm = p.pwm0.init(clocks).unwrap();
    let mut safe = p
        .safety
        .gpio12(pwm.channel0, Config::from_ticks(5_000))
        .unwrap()
        .gpio13(pwm.channel1, Config::from_ticks(5_000))
        .unwrap()
        .gpio7()
        .unwrap()
        .gpio8()
        .unwrap();
    loop {
        match safe.service() {
            Phase::Offered => safe.arm_local(),
            Phase::Armed => {
                let command = (
                    DutyTicks::new(2_500),
                    DutyTicks::new(1_000),
                    PinState::Low,
                    PinState::High,
                );
                let _ = safe.drive_local(|| command);
            }
            _ => {}
        }
    }
}

fn main() {}
