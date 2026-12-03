//! The outputs a [`super::Safe`] drives: the declared PWM channels and GPIO levels. Only the
//! generated `rp1::safety` creates them (each from its declared pin, after the FORCE), and
//! only this module implements [`Outputs`].
use super::io::{self, ReadBack};
use crate::{
    linux_blocks::Mmio,
    pwm::{self, DutyTicks},
};
use embedded_hal::digital::PinState;

pub(super) mod sealed {
    pub trait Sealed {}
}

/// The outputs of one [`super::Safe`]: one declared output, a tuple of two to four of them in
/// declaration order (rp1-build refuses a declaration with more), or `()` for a declaration
/// with EN only. Sealed: the gate's guarantees rest on what
/// each implementation writes (never IO_BANK0 or PADS, every store read back).
pub trait Outputs: sealed::Sealed {
    type Command: Copy + PartialEq;
    /// The command written before every release: nothing driven.
    const IDLE: Self::Command;
    /// Issue `command`, each store read back.
    #[doc(hidden)]
    fn __apply(&mut self, command: Self::Command) -> Result<(), ReadBack>;
    /// Issue `command` output by output; `failed` runs for a store that does not read back
    /// before any later output's store, so the caller can force the pins first.
    #[doc(hidden)]
    fn __apply_each(&mut self, command: Self::Command, failed: &mut impl FnMut(ReadBack)) {
        if let Err(error) = self.__apply(command) {
            failed(error);
        }
    }
    /// Upper bound, µs, from the readback of a command to its effect at the pins.
    #[doc(hidden)]
    fn __settle_us(&self) -> u32;
}

/// A declared PWM output: channel `C` of block `N`, pinless (the gate owns the pin). The
/// command is the duty in ticks of 20 ns, clipped to the period; IDLE is duty 0 (low).
///
/// Settle: the duty's store is read back (it has reached the block), and the block takes a new
/// duty at the next period boundary (datasheet): two periods are counted (DOC; H on hardware).
pub struct PwmOutput<const N: u8, const C: u8, I = ()> {
    channel: pwm::Channel<N, C, pwm::Running, I>,
}
impl<const N: u8, const C: u8, I> PwmOutput<N, C, I> {
    /// Start the channel with IDLE (`crate::pwm::start_gated`).
    pub(super) fn start(config: pwm::Config) -> Result<Self, pwm::Error> {
        let (channel, _) = pwm::start_gated::<N, C, I>(&mut Mmio, config)?;
        Ok(Self { channel })
    }
    /// The period and settle of `config`, µs: two periods, rounded up.
    pub(super) fn settle_of(config: pwm::Config) -> Result<u32, pwm::Error> {
        Ok(two_periods_us(config.actual()?))
    }
}
fn two_periods_us(actual: pwm::Actual) -> u32 {
    u32::try_from((2 * actual.period().ticks()).div_ceil(1000)).unwrap_or(u32::MAX)
}
impl<const N: u8, const C: u8, I> sealed::Sealed for PwmOutput<N, C, I> {}
impl<const N: u8, const C: u8, I> Outputs for PwmOutput<N, C, I> {
    type Command = DutyTicks;
    const IDLE: DutyTicks = DutyTicks::new(0);
    #[inline]
    fn __apply(&mut self, command: DutyTicks) -> Result<(), ReadBack> {
        let period = u32::try_from(self.channel.actual().cycle_ticks()).unwrap_or(u32::MAX);
        pwm::duty_gated(&mut Mmio, N, C, command.ticks().min(period)).map_err(|_| ReadBack {
            address: pwm::duty_address(N, C),
        })
    }
    fn __settle_us(&self) -> u32 {
        two_periods_us(self.channel.actual())
    }
}

/// A declared GPIO output driven through RIO, safe level `SAFE_HIGH`. The command is the RIO
/// level; IDLE is the safe level. Settle 0: the store to RIO OUT is read back, and the pad
/// follows RIO OUT without a clock (H).
pub struct GpioOutput<const P: u8, const SAFE_HIGH: bool> {
    _local: core::marker::PhantomData<*mut ()>,
}
impl<const P: u8, const SAFE_HIGH: bool> GpioOutput<P, SAFE_HIGH> {
    /// RIO OUT at IDLE, then OE: both read back. CTRL is the gate's (forced: RIO is not out).
    pub(super) fn start() -> Result<Self, ReadBack> {
        io::rio(io::rio_out(), P, SAFE_HIGH)?;
        io::rio(io::rio_oe(), P, true)?;
        Ok(Self {
            _local: core::marker::PhantomData,
        })
    }
}
impl<const P: u8, const SAFE_HIGH: bool> sealed::Sealed for GpioOutput<P, SAFE_HIGH> {}
impl<const P: u8, const SAFE_HIGH: bool> Outputs for GpioOutput<P, SAFE_HIGH> {
    type Command = PinState;
    const IDLE: PinState = if SAFE_HIGH {
        PinState::High
    } else {
        PinState::Low
    };
    #[inline]
    fn __apply(&mut self, command: PinState) -> Result<(), ReadBack> {
        io::rio(io::rio_out(), P, command == PinState::High)
    }
    fn __settle_us(&self) -> u32 {
        0
    }
}

/// A declaration with EN only.
impl sealed::Sealed for () {}
impl Outputs for () {
    type Command = ();
    const IDLE: () = ();
    fn __apply(&mut self, (): ()) -> Result<(), ReadBack> {
        Ok(())
    }
    fn __settle_us(&self) -> u32 {
        0
    }
}

macro_rules! tuple_outputs {
    ($($t:ident $i:tt),+) => {
        impl<$($t: Outputs),+> sealed::Sealed for ($($t,)+) {}
        /// Several outputs under one gate, applied in order; they settle when the slowest does.
        /// A store that does not read back does not stop the later outputs (IDLE still reaches
        /// them, behind the FORCE the caller issues first); the first such store is the result.
        impl<$($t: Outputs),+> Outputs for ($($t,)+) {
            type Command = ($($t::Command,)+);
            const IDLE: Self::Command = ($($t::IDLE,)+);
            fn __apply(&mut self, command: Self::Command) -> Result<(), ReadBack> {
                let mut first = None;
                self.__apply_each(command, &mut |error| {
                    first.get_or_insert(error);
                });
                first.map_or(Ok(()), Err)
            }
            fn __apply_each(&mut self, command: Self::Command, failed: &mut impl FnMut(ReadBack)) {
                $(self.$i.__apply_each(command.$i, failed);)+
            }
            fn __settle_us(&self) -> u32 {
                let mut longest = 0;
                $(longest = longest.max(self.$i.__settle_us());)+
                longest
            }
        }
    };
}
tuple_outputs!(A 0, B 1);
tuple_outputs!(A 0, B 1, C 2);
tuple_outputs!(A 0, B 1, C 2, D 3);
