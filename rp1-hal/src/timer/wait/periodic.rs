//! Absolute control periods on a core-local wait alarm.

use super::{ActiveAlarm, WaitAlarm, WaitTimer};
use crate::{
    InitError, Try,
    timer::{Alarm, Deadline, Duration, Error, Instant, MAX_ARM, Timer},
};
use rp1_rt::interrupt::{AlarmIrq, Binding, ThreadGuard};

/// A fixed period on the 1 MHz timer. Tick n falls at start + n × period.
///
/// Each successful wait consumes one tick and skips any other ticks already due.
/// The result is the number skipped, i.e. whole periods since the pending deadline.
/// The next tick is strictly future at the observation, even after a delayed wake.
/// Observe at least once per half of the 64-bit counter range.
///
/// Use [`Self::wait`] for IRQ/WFE, [`Self::polling`] to spin, or [`Self::try_wait`]
/// for one sample. All three share the same schedule.
pub struct Periodic {
    timer: WaitTimer,
    next: u64,
    period: u32,
}

impl Periodic {
    /// Start at the current counter sample with the generated `p.wait_timer`.
    /// Accepts 2 through `i32::MAX` ticks. Otherwise returns [`Error::InvalidDeadline`]
    /// and the timer in [`InitError::into_parts`].
    pub fn new(timer: WaitTimer, period: Duration) -> Result<Self, InitError<WaitTimer, Error>> {
        let period = period.ticks();
        if !(2..=MAX_ARM).contains(&period) {
            return Err(InitError::new(Error::InvalidDeadline, timer));
        }
        Ok(Self {
            timer,
            next: Timer::new().now().ticks().wrapping_add(u64::from(period)),
            period,
        })
    }

    /// Like [`Self::new`] for a dedicated `periodic = "ALARMn"` declaration.
    /// Pass `p.periodic` and `p.irq.TIMER_n`.
    ///
    /// # Safety
    /// The declaring core's TIMER_n handler must forward every entry exclusively
    /// to [`Self::on_interrupt`] with the same alarm number.
    pub unsafe fn from_alarm<const N: u8, const IRQ: u8, const CORE: u8>(
        alarm: Alarm<N>,
        irq: Binding<AlarmIrq<N>, IRQ, CORE>,
        period: Duration,
    ) -> Result<Self, InitError<WaitTimer, Error>> {
        // SAFETY: The caller supplies the matching dispatcher on CORE.
        Self::new(unsafe { WaitTimer::__bind(alarm, irq) }, period)
    }

    /// Acknowledge the dedicated alarm and wake the waiting thread.
    ///
    /// # Safety
    /// Only call from the owning core's TIMER_N handler for [`Self::from_alarm`].
    #[inline(always)]
    pub unsafe fn on_interrupt<const N: u8>() {
        const { assert!(N < 4) };
        // SAFETY: This is the exclusive handler for the bound alarm.
        unsafe { WaitTimer::__on_interrupt::<N>() }
    }

    /// Borrow the alarm for other deadline waits between ticks.
    pub fn wait_timer(&mut self) -> &mut WaitTimer {
        &mut self.timer
    }

    /// Sample once without arming. An early sample leaves the tick pending.
    pub fn try_wait(&mut self) -> Result<Try<u64>, Error> {
        Ok(match lateness(Timer::new().now().ticks(), self.next) {
            Some(late) => Try::Ready(self.advance(late)),
            None => Try::WouldBlock,
        })
    }

    /// Select the default IRQ/WFE wait explicitly.
    pub fn blocking(&mut self) -> &mut Self {
        self
    }

    /// Wait in unmasked thread mode. An alarm or context failure leaves the tick pending.
    #[rp1_rt::isram]
    pub fn wait(&mut self) -> Result<u64, Error> {
        let late = {
            let mut alarm = ActiveAlarm {
                timer: self.timer.thread_context()?.timer,
                armed: false,
            };
            let late = wait_due(&mut alarm, self.next, || Timer::new().now().ticks())?;
            alarm.finish()?;
            late
        };
        Ok(self.advance(late))
    }

    /// Select explicit polling without arming the alarm.
    pub fn polling(&mut self) -> PeriodicPolling<'_> {
        PeriodicPolling(self)
    }

    fn advance(&mut self, late: u64) -> u64 {
        let period = u64::from(self.period);
        self.next = self.next.wrapping_add(period);
        if late < period {
            return 0;
        }
        self.skip(late)
    }

    // Keep the M3's software division off the on-time path and out of ISRAM.
    #[rp1_rt::cold]
    fn skip(&mut self, late: u64) -> u64 {
        let period = u64::from(self.period);
        let missed = late / period;
        self.next = self.next.wrapping_add(missed * period);
        missed
    }
}

/// Explicit busy-wait access from [`Periodic::polling`].
pub struct PeriodicPolling<'a>(&'a mut Periodic);

impl PeriodicPolling<'_> {
    /// Spin in unmasked thread mode until a tick is due. Returns the skipped count.
    #[rp1_rt::isram]
    pub fn wait(&mut self) -> Result<u64, Error> {
        ThreadGuard::new()?;
        loop {
            if let Try::Ready(missed) = self.0.try_wait()? {
                return Ok(missed);
            }
            core::hint::spin_loop();
        }
    }
}

fn lateness(now: u64, next: u64) -> Option<u64> {
    let late = now.wrapping_sub(next);
    ((late as i64) >= 0).then_some(late)
}

pub(super) fn wait_due(
    alarm: &mut impl WaitAlarm,
    next: u64,
    mut now: impl FnMut() -> u64,
) -> Result<u64, Error> {
    if let Some(late) = lateness(now(), next) {
        return Ok(late);
    }
    alarm.arm(Deadline::at(Instant::from_ticks(next)))?;
    // The compare may have passed during the write. Check before WFE and
    // after any event, using the same full sample for the overrun count.
    loop {
        if let Some(late) = lateness(now(), next) {
            return Ok(late);
        }
        alarm.sleep();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_mmio::{Trace, record, set},
        timer::{RAWH, RAWL},
    };

    fn time(tick: u64) {
        set(RAWH, (tick >> 32) as u32);
        set(RAWL, tick as u32);
    }

    fn start(tick: u64, period: u32) -> Periodic {
        time(tick);
        // SAFETY: The host fixture supplies the pair and never enables a real IRQ.
        unsafe {
            Periodic::from_alarm(
                Alarm::<1>::new(),
                Binding::<AlarmIrq<1>, 27, 1>::new(),
                Duration::from_ticks(period),
            )
        }
        .unwrap()
    }

    #[test]
    fn early_on_time_and_fractionally_late_keep_the_original_phase() {
        let trace = record(Trace::default(), || {
            let mut ticks = start(90, 10);
            for (now, expected) in [
                (99, Try::WouldBlock),
                (100, Try::Ready(0)),
                (119, Try::Ready(0)),
                (119, Try::WouldBlock),
                (120, Try::Ready(0)),
            ] {
                time(now);
                assert_eq!(ticks.try_wait(), Ok(expected));
            }
        });
        assert!(trace.writes.is_empty());
    }

    #[test]
    fn whole_periods_are_skipped_in_one_step_even_across_multiple_low_word_wraps() {
        record(Trace::default(), || {
            for missed in [1, 3, 1u64 << 33] {
                for fraction in [0, 5] {
                    let mut ticks = start(90, 10);
                    time(100 + missed * 10 + fraction);
                    assert_eq!(ticks.try_wait(), Ok(Try::Ready(missed)));
                    assert_eq!(ticks.try_wait(), Ok(Try::WouldBlock));
                    time(110 + missed * 10);
                    assert_eq!(ticks.try_wait(), Ok(Try::Ready(0)));
                }
            }
        });
    }

    #[test]
    fn deadlines_cross_low_word_and_full_counter_wrap() {
        record(Trace::default(), || {
            for last in [u64::from(u32::MAX), u64::MAX] {
                let mut ticks = start(last - 4, 10);
                time(last);
                assert_eq!(ticks.try_wait(), Ok(Try::WouldBlock));
                time(last.wrapping_add(6));
                assert_eq!(ticks.try_wait(), Ok(Try::Ready(0)));
                time(last.wrapping_add(36));
                assert_eq!(ticks.try_wait(), Ok(Try::Ready(2)));
            }
        });
    }

    #[test]
    fn rejects_one_tick_and_out_of_range_periods_without_losing_the_timer() {
        record(Trace::default(), || {
            let mut timer = start(0, 2).timer;
            for period in [0, 1, MAX_ARM + 1, u32::MAX] {
                let Err(error) = Periodic::new(timer, Duration::from_ticks(period)) else {
                    panic!("accepted {period}");
                };
                assert_eq!(*error.error(), Error::InvalidDeadline);
                timer = error.into_parts();
            }
            assert!(Periodic::new(timer, Duration::from_ticks(MAX_ARM)).is_ok());
        });
    }

    #[test]
    fn refused_waits_leave_the_due_tick_pending() {
        record(Trace::default(), || {
            let mut ticks = start(0, 10);
            time(30);
            // The host cannot enter a hardware thread context.
            assert_eq!(ticks.blocking().wait(), Err(Error::WrongContext));
            assert_eq!(ticks.polling().wait(), Err(Error::WrongContext));
            assert_eq!(ticks.try_wait(), Ok(Try::Ready(2)));
        });
    }
}
