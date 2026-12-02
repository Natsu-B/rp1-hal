//! Decision A: the generated `p.safety` owns every declared pin. No other channel or pin, no
//! output left out or added, no handle to a declared pin, no outputs of the application's own.
include!("../safety_generated.inc");
use rp1_hal::{
    pwm::{Channels, Config},
    safety::{Outputs, PwmOutput, Safe},
};

fn another_channel(p: rp1::Proc1Resources, pwm: Channels<0>) {
    let _ = p.safety.gpio12(pwm.channel1, Config::from_ticks(5_000));
}

fn an_output_left_out(p: rp1::Proc1Resources, pwm: Channels<0>) -> Safe<PwmOutput<0, 0>> {
    p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000)).unwrap()
}

fn an_output_added(p: rp1::Proc1Resources, pwm: Channels<0>) {
    let stage = p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000)).unwrap();
    let safe = stage.gpio7().unwrap();
    let _ = safe.gpio13(pwm.channel1, Config::from_ticks(5_000));
}

fn out_of_order(p: rp1::Proc1Resources) {
    let _ = p.safety.gpio7();
}

fn a_declared_pin(p: rp1::Proc1Resources) {
    let _ = p.pins.gpio12;
    let _ = p.pins.gpio7;
    let _ = p.pins.gpio6;
}

fn twice(p: rp1::Proc1Resources, pwm: Channels<0>) {
    let _ = p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000));
    let _ = p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000));
}

struct Mine;
impl Outputs for Mine {
    type Command = u32;
    const IDLE: u32 = 0;
    fn __apply(&mut self, _: u32) -> Result<(), rp1_hal::safety::ReadBack> {
        Ok(())
    }
    fn __settle_us(&self) -> u32 {
        0
    }
}

fn main() {}
