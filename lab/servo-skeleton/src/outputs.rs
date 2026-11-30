//! PWM output on GPIO12 and a quadrature encoder on GPIO22/23.

use crate::{control, rp1};
use pio_motion::{Encoder, quadrature};
use rp1_hal::{
    clocks::Clocks,
    fugit::RateExtU32,
    gpio::PadConfig,
    pio::{Buffers, PIOBuilder, PIOExt, Pins, ShiftDirection},
    pwm::{Config, DutyTicks},
};

pub fn run(p: rp1::Proc1Resources, clocks: &Clocks) -> ! {
    let mut pwm = p.pwm0.init(clocks).unwrap();
    let cycle = pwm
        .channel0
        .configure(Config::from_frequency(20.kHz()))
        .unwrap()
        .cycle_ticks() as u32;
    let output = pwm.channel0.output(p.pins.gpio12);
    let mut output = output.enable().unwrap_or_else(|_| panic!("PWM enable"));

    let (pio, sms) = p.pio.split_wait(clocks).unwrap();
    let program = pio.install(&quadrature()).unwrap();
    let pad = PadConfig::INPUT_DEFAULT;
    let (sampler, mut rx, _tx) = PIOBuilder::from_installed_program(&program)
        .clock_divisor_fixed_point(100, 0)
        .in_pin_base(22)
        .in_count(2)
        .in_shift_direction(ShiftDirection::Left)
        .buffers(Buffers::OnlyRx)
        .pins(
            Pins::new()
                .input(p.pins.gpio22, pad)
                .input(p.pins.gpio23, pad),
        )
        .build(sms.sm0)
        .unwrap();
    let _sampler = sampler.start().unwrap();

    let mut encoder = Encoder::new(0);
    control(p.link, p.wait_timer, || {
        while let Some(ab) = rx.read() {
            // A lost position stays lost and turns the output off.
            let _ = encoder.sample(ab, rx.stalled());
        }
        let position = encoder.position();
        let duty = position.map_or(0, |at| at.unsigned_abs().min(cycle));
        output.try_set_duty_ticks(DutyTicks::new(duty)).unwrap();
        (position.unwrap_or(0) as u32, duty)
    })
}
