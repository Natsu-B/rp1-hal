//! [`Outputs`] for the HAL's PWM channels and GPIO outputs, and tuples of them.
use super::Outputs;
use crate::{
    gpio::{self, Pin},
    pwm::{self, DutyTicks},
};
use embedded_hal::digital::{OutputPin, PinState};
use fugit::MicrosDurationU32;

/// A running PWM output. IDLE is duty 0 (low in normal polarity); a duty above the period is
/// clipped to the period. Settles in two periods: DUTY takes effect at the next period
/// boundary (datasheet; H on hardware).
impl<const N: u8, const C: u8, const P: u8, I> Outputs for pwm::Output<N, C, P, pwm::Running, I> {
    type Command = DutyTicks;
    const IDLE: DutyTicks = DutyTicks::new(0);
    fn apply(&mut self, command: DutyTicks) {
        let period = u32::try_from(self.actual().cycle_ticks()).unwrap_or(u32::MAX);
        // Within the period the write cannot fail.
        let _ = self.try_set_duty_ticks(DutyTicks::new(command.ticks().min(period)));
    }
    fn settle(&self) -> MicrosDurationU32 {
        let period_ns = self.actual().period().ticks();
        MicrosDurationU32::from_ticks(
            u32::try_from((2 * period_ns).div_ceil(1000)).unwrap_or(u32::MAX),
        )
    }
}

/// A GPIO output: the command is the RIO level. IDLE is low.
impl<const N: u8> Outputs for Pin<N, gpio::Output> {
    type Command = PinState;
    const IDLE: PinState = PinState::Low;
    fn apply(&mut self, command: PinState) {
        let Ok(()) = self.set_state(command);
    }
    fn settle(&self) -> MicrosDurationU32 {
        MicrosDurationU32::from_ticks(0)
    }
}

macro_rules! tuple_outputs {
    ($($t:ident $i:tt),+) => {
        /// Several outputs under one gate, applied in order; they settle when the slowest does.
        impl<$($t: Outputs),+> Outputs for ($($t,)+) {
            type Command = ($($t::Command,)+);
            const IDLE: Self::Command = ($($t::IDLE,)+);
            fn apply(&mut self, command: Self::Command) {
                $(self.$i.apply(command.$i);)+
            }
            fn settle(&self) -> MicrosDurationU32 {
                let mut longest = MicrosDurationU32::from_ticks(0);
                $(longest = longest.max(self.$i.settle());)+
                longest
            }
        }
    };
}
tuple_outputs!(A 0, B 1);
tuple_outputs!(A 0, B 1, C 2);
tuple_outputs!(A 0, B 1, C 2, D 3);
