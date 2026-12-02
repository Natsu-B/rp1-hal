//! PWM output on GPIO12 and a quadrature encoder on GPIO22/23. With `safety` the PWM output is
//! released by the safety gate only, with EN on GPIO13.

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
    let output = output.enable().unwrap_or_else(|_| panic!("PWM enable"));
    #[cfg(not(feature = "safety"))]
    let mut output = output;
    #[cfg(feature = "safety")]
    let mut output = p.safety.into_safe(p.pins.gpio13, output).unwrap();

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
        #[cfg(not(feature = "safety"))]
        output.try_set_duty_ticks(DutyTicks::new(duty)).unwrap();
        #[cfg(feature = "safety")]
        {
            if output.service().state == rp1_hal::safety::State::Idle {
                output.arm_local();
            }
            let _ = output.drive_local(|| DutyTicks::new(duty));
        }
        (position.unwrap_or(0) as u32, duty)
    })
}
