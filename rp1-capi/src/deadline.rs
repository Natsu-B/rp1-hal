//! Deadlines cross the C ABI as `CLOCK_MONOTONIC` nanoseconds.
use crate::error::Failure;
use rp1_linux::Error;
use std::time::{Duration, Instant};

/// The deadline `us` microseconds from now, in CLOCK_MONOTONIC nanoseconds.
///
/// It saturates at UINT64_MAX, which is over 500 years after boot. One deadline can bound several
/// calls. A deadline that has passed, such as 0, does not wait.
#[unsafe(no_mangle)]
pub extern "C" fn rp1_deadline_after_us(us: u64) -> u64 {
    after(monotonic_ns(), us)
}

fn after(now_ns: u64, us: u64) -> u64 {
    now_ns.saturating_add(us.saturating_mul(1000))
}

fn monotonic_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is writable.
    let failed = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    // `Instant::now` panics too. A made-up time could turn a past deadline into a long wait.
    assert_eq!(failed, 0, "cannot read CLOCK_MONOTONIC");
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// `deadline_ns` as an `Instant`. `Instant` is read first, so a pause between the two clock
/// reads moves the deadline earlier, not later.
pub(crate) fn instant(deadline_ns: u64) -> Result<Instant, Failure> {
    let now = Instant::now();
    let left = Duration::from_nanos(deadline_ns.saturating_sub(monotonic_ns()));
    Ok(now.checked_add(left).ok_or(Error::InvalidDeadline)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_saturates() {
        assert_eq!(after(5, 0), 5);
        assert_eq!(after(5, 2), 2005);
        assert_eq!(after(5, u64::MAX / 1000 + 1), u64::MAX);
        assert_eq!(after(u64::MAX - 999, 1), u64::MAX);
        assert_eq!(rp1_deadline_after_us(u64::MAX), u64::MAX);
    }

    #[test]
    fn past_deadlines_have_expired_and_future_ones_are_not_late() {
        assert!(instant(0).unwrap() <= Instant::now());
        assert!(instant(monotonic_ns()).unwrap() <= Instant::now());
        let minute = Duration::from_secs(60);
        let end = instant(rp1_deadline_after_us(60_000_000)).unwrap();
        assert!(end > Instant::now());
        assert!(end <= Instant::now() + minute);
        assert!(instant(u64::MAX).unwrap() > Instant::now() + minute);
    }
}
