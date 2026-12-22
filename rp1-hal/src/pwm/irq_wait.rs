//! Deadline-bounded waits for the per-channel counter reload latches.

use super::{CLR, Channel, Error, INTE, Mmio, Running, SET, Token, base};
use crate::{
    driver_irq::{self, CoreState, Limit, Managed, SlotLine, Source},
    pac::Interrupt,
    scmi::Registers,
    timer::{self, Deadline, Timer, WaitTimer},
};
use core::marker::PhantomData;
use rp1_proto::BlockId;
use rp1_rt::interrupt::{Binding, BlockIrq, Slot, ThreadGuard};

const INTR: usize = 0x54;
const RELOAD0: u32 = 1 << 5;

/// The declaration reserves this PWM block's reload interrupt for the HAL.
#[derive(Debug)]
pub struct Irq<const CORE: u8>(());

/// An error from a bounded reload wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaitError {
    /// The PWM clock is no longer configured for 50 MHz.
    Clock(Error),
    /// A reload wait already owns the block's interrupt.
    Busy,
    /// No reload was seen by the deadline. The channel keeps running.
    Timeout,
    /// The wait could not run; see [`timer::Error`] for the remedy.
    Wait(timer::Error),
}

impl From<timer::Error> for WaitError {
    fn from(error: timer::Error) -> Self {
        match error {
            timer::Error::Timeout => Self::Timeout,
            error => Self::Wait(error),
        }
    }
}

/// IRQ-backed reload waits on a running channel, from [`Channel::blocking`].
pub struct Blocking<'a, const N: u8, const C: u8, const CORE: u8> {
    _channel: &'a mut Channel<N, C, Running, Irq<CORE>>,
    timer: &'a mut WaitTimer,
}

/// Explicitly polled reload waits on a running channel, from [`Channel::polling`].
pub struct Polling<'a, const N: u8, const C: u8, I> {
    channel: &'a mut Channel<N, C, Running, I>,
}

impl From<driver_irq::Error> for WaitError {
    fn from(error: driver_irq::Error) -> Self {
        match error {
            driver_irq::Error::Busy => Self::Busy,
            driver_irq::Error::IrqUnavailable => timer::Error::IrqUnavailable.into(),
        }
    }
}

struct ReloadSource {
    base: usize,
    armed: u32,
}

impl ReloadSource {
    const fn new(block: u8) -> Self {
        Self {
            base: base(block),
            armed: 0,
        }
    }
}

impl<I: Registers> Source<I> for ReloadSource {
    type Error = WaitError;

    fn is_armed(&self) -> bool {
        self.armed != 0
    }

    fn arm(&mut self, io: &mut I, mask: u32) -> Result<bool, WaitError> {
        if self.armed != 0 {
            return Err(WaitError::Busy);
        }
        self.armed = mask;
        io.write(self.base + INTE + SET, mask);
        Ok(true)
    }

    fn service(&mut self, io: &mut I) -> u32 {
        let pending = io.read(self.base + INTR) & self.armed;
        if pending != 0 {
            // Keep the W1C latch for thread mode, even if the IRQ beats its first probe.
            io.write_relaxed(self.base + INTE + CLR, pending);
            self.armed = 0;
        }
        pending
    }

    fn retire(&mut self, io: &mut I) {
        if self.armed != 0 {
            io.write(self.base + INTE + CLR, self.armed);
            self.armed = 0;
        }
    }
}

type State<const CORE: u8> = CoreState<ReloadSource, SlotLine, CORE>;

fn proc0<const N: u8>() -> &'static State<0> {
    static PWM0: State<0> = Slot::new(Managed::new(ReloadSource::new(0)));
    static PWM1: State<0> = Slot::new(Managed::new(ReloadSource::new(1)));
    const { assert!(N < 2) };
    if N == 0 { &PWM0 } else { &PWM1 }
}

fn proc1<const N: u8>() -> &'static State<1> {
    static PWM0: State<1> = Slot::new(Managed::new(ReloadSource::new(0)));
    static PWM1: State<1> = Slot::new(Managed::new(ReloadSource::new(1)));
    const { assert!(N < 2) };
    if N == 0 { &PWM0 } else { &PWM1 }
}

macro_rules! binding {
    ($number:literal, $block:ident, $vector:ident) => {
        impl<const CORE: u8> Token<$number, Irq<CORE>> {
            /// # Safety
            /// Generated resources only. The declaration must exclusively own the block
            /// and install its reload IRQ handler on CORE.
            #[doc(hidden)]
            pub unsafe fn __new(
                line: Binding<
                    BlockIrq<{ BlockId::$block as u16 }>,
                    { Interrupt::$vector as u8 },
                    CORE,
                >,
            ) -> Self {
                const { assert!(CORE < 2) };
                let line = SlotLine::new(line);
                if CORE == 0 {
                    driver_irq::bind(proc0::<$number>(), line);
                } else {
                    driver_irq::bind(proc1::<$number>(), line);
                }
                Self {
                    _private: PhantomData,
                }
            }
        }
    };
}
binding!(0, Pwm0, PWM0);
binding!(1, Pwm1, PWM1);

/// # Safety
/// Only the generated handler for the bound PWM block on CORE may call this.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __on_interrupt<const N: u8, const CORE: u8>() -> driver_irq::Serviced {
    const { assert!(CORE < 2) };
    if CORE == 0 {
        driver_irq::on_interrupt(proc0::<N>(), &mut Mmio)
    } else {
        driver_irq::on_interrupt(proc1::<N>(), &mut Mmio)
    }
}

impl<const N: u8, const C: u8, const CORE: u8> Channel<N, C, Running, Irq<CORE>> {
    /// Borrow the channel for reload waits using the block's IRQ, the wait alarm and WFE.
    pub fn blocking<'a>(&'a mut self, timer: &'a mut WaitTimer) -> Blocking<'a, N, C, CORE> {
        Blocking {
            _channel: self,
            timer,
        }
    }
}

impl<const N: u8, const C: u8, I> Channel<N, C, Running, I> {
    /// Select explicit polling for reload waits.
    pub fn polling(&mut self) -> Polling<'_, N, C, I> {
        Polling { channel: self }
    }
}

impl<const N: u8, const C: u8, const CORE: u8> Blocking<'_, N, C, CORE> {
    /// Wait in thread mode for this channel's next counter reload using IRQ/WFE.
    ///
    /// Clears an earlier reload after admission. Multiple reloads can coalesce
    /// into a single latch. An elapsed deadline returns [`WaitError::Timeout`] before the
    /// reload flag is cleared. A timeout leaves the channel running.
    pub fn wait_reload_until(&mut self, end: Deadline) -> Result<(), WaitError> {
        wait_reload::<N, CORE>(RELOAD0 << C, self.timer, end)
    }
}

fn wait_reload<const N: u8, const CORE: u8>(
    mask: u32,
    timer: &mut WaitTimer,
    end: Deadline,
) -> Result<(), WaitError> {
    let intr = base(N) + INTR;
    let mut first = true;
    let probe = |io: &mut Mmio| {
        if core::mem::take(&mut first) {
            if let Err(error) = super::clock_current(io, N) {
                return Some(Err(WaitError::Clock(error)));
            }
            io.write(intr, mask);
            return None;
        }
        (io.read(intr) & mask != 0).then_some(Ok(()))
    };
    let limit = Limit::Absolute(end);
    if CORE == 0 {
        driver_irq::wait_for(proc0::<N>(), &mut Mmio, timer, limit, mask, probe)
    } else {
        driver_irq::wait_for(proc1::<N>(), &mut Mmio, timer, limit, mask, probe)
    }
}

impl<const N: u8, const C: u8, I> Polling<'_, N, C, I> {
    /// Explicitly poll for the next counter reload. An elapsed deadline returns
    /// [`WaitError::Timeout`] before the reload flag is cleared. A timeout leaves PWM running.
    pub fn wait_reload_until(&mut self, end: Deadline) -> Result<(), WaitError> {
        let _thread = ThreadGuard::new().map_err(timer::Error::from)?;
        let timer = Timer::new();
        let check_clock = || self.channel.check_clock();
        poll_reload(
            &mut Mmio,
            base(N) + INTR,
            RELOAD0 << C,
            end,
            check_clock,
            || timer.now(),
        )
    }
}

fn poll_reload(
    io: &mut impl Registers,
    intr: usize,
    mask: u32,
    end: Deadline,
    check_clock: impl FnOnce() -> Result<(), Error>,
    mut now: impl FnMut() -> timer::Instant,
) -> Result<(), WaitError> {
    end.check(now())?;
    check_clock().map_err(WaitError::Clock)?;
    io.write(intr, mask);
    while now() < end.instant() {
        if io.read(intr) & mask != 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    if io.read(intr) & mask != 0 {
        Ok(())
    } else {
        Err(WaitError::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pwm1 {
        raw: u32,
        enabled: u32,
    }

    impl Registers for Pwm1 {
        fn read(&mut self, address: usize) -> u32 {
            assert_eq!(address, base(1) + INTR);
            self.raw
        }

        fn write(&mut self, address: usize, value: u32) {
            match address - base(1) - INTE {
                SET => self.enabled |= value,
                CLR => self.enabled &= !value,
                _ => panic!("unexpected PWM write"),
            }
        }
    }

    #[test]
    fn polling_refuses_an_elapsed_deadline_before_clearing_the_reload() {
        let mut io = Pwm1 { raw: 0, enabled: 0 };
        let now = timer::Instant::from_ticks(9);
        let end = Deadline::after_ticks(now, 0).unwrap();
        let clock = || -> Result<(), Error> { panic!("checked the clock") };
        assert_eq!(
            poll_reload(&mut io, base(1) + INTR, RELOAD0, end, clock, || now),
            Err(WaitError::Timeout)
        );
        assert_eq!(
            WaitError::from(timer::Error::Masked),
            WaitError::Wait(timer::Error::Masked)
        );
    }

    #[test]
    fn service_preserves_reload_latch_and_other_channel() {
        let mine = RELOAD0 << 2;
        let peer = RELOAD0 << 1;
        let mut io = Pwm1 {
            raw: peer,
            enabled: peer,
        };
        let mut source = ReloadSource::new(1);
        assert_eq!(source.arm(&mut io, mine), Ok(true));
        assert_eq!(source.service(&mut io), 0);
        assert_eq!(io.enabled, peer | mine);

        io.raw |= mine;
        assert_eq!(source.service(&mut io), mine);
        assert_eq!(io.raw, peer | mine);
        assert_eq!(io.enabled, peer);
        assert_eq!(source.service(&mut io), 0);

        assert_eq!(source.arm(&mut io, mine), Ok(true));
        source.retire(&mut io);
        assert_eq!(source.service(&mut io), 0);
        assert_eq!(io.enabled, peer);
    }
}
