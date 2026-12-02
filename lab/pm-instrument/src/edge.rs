const CALIBRATION_TICKS: u32 = 1000;

#[derive(Clone, Copy)]
pub struct Edge {
    pub us: u32,
    pub lo: u32,
    pub hi: u32,
}

#[inline(always)]
pub fn sample_edge(
    mut now: impl FnMut() -> u32,
    mut stamp: impl FnMut() -> u32,
    target: Option<u32>,
) -> Option<Edge> {
    let mut start = now();
    if let Some(target) = target {
        // Keep the target test ahead of both stamps, including stamps carried from the prior iteration.
        let preceding = target.wrapping_sub(1);
        while (start.wrapping_sub(preceding) as i32) < 0 {
            start = now();
        }
        if start != preceding {
            return None;
        }
    }
    let mut lo = stamp();
    let mut us = now();
    loop {
        let next_lo = stamp();
        let next_us = now();
        let hi = stamp();
        if next_us == us.wrapping_add(1) {
            return Some(Edge {
                us: next_us,
                lo,
                hi,
            });
        }
        if next_us.wrapping_sub(start) > 50 {
            return None;
        }
        lo = next_lo;
        us = next_us;
    }
}

#[inline(always)]
pub fn calibration_end(
    begin: u32,
    mut now: impl FnMut() -> u32,
    sample: impl FnOnce(Option<u32>) -> Option<Edge>,
) -> Option<Edge> {
    // Enter ISRAM before tick 999 so call overhead stays clear of the target edge.
    while now().wrapping_sub(begin) < CALIBRATION_TICKS - 10 {
        core::hint::spin_loop();
    }
    let target = begin.wrapping_add(CALIBRATION_TICKS);
    sample(Some(target)).filter(|edge| edge.us == target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn acquire(begin: u32, readings: &[u32]) -> Option<Edge> {
        let times = Cell::new(readings);
        let now = || {
            let (&tick, rest) = times.get().split_first().expect("unexpected TIMER read");
            times.set(rest);
            tick
        };
        let mut cycles = 0;
        calibration_end(begin, now, |target| {
            sample_edge(
                now,
                || {
                    cycles += 1;
                    cycles
                },
                target,
            )
        })
    }

    #[test]
    fn brackets_edge_1000_when_the_old_search_starts_too_late() {
        let end = acquire(10, &[1008, 1008, 1008, 1009, 1009, 1010, 1010, 1011]).unwrap();
        assert_eq!((end.us, end.lo, end.hi), (1010, 1, 3));
    }

    #[test]
    fn rejects_when_one_read_skips_the_target_tick() {
        assert!(acquire(10, &[1009, 1009, 1009, 1011, 1011, 1012]).is_none());
    }

    #[test]
    fn rejects_when_search_begins_on_the_target_tick() {
        assert!(acquire(10, &[1009, 1009, 1010, 1010, 1011]).is_none());
    }

    #[test]
    fn rejects_a_later_edge_if_the_first_stamps_miss_the_target() {
        assert!(acquire(10, &[1009, 1009, 1010, 1011]).is_none());
    }

    #[test]
    fn rejects_when_the_preceding_tick_was_missed() {
        assert!(acquire(10, &[1008, 1008, 1008, 1010, 1010, 1011, 1011, 1012]).is_none());
    }

    #[test]
    fn brackets_the_target_across_timer_wrap() {
        let last = u32::MAX;
        let end = acquire(last - 999, &[last - 1, last - 1, last, last, 0]).unwrap();
        assert_eq!((end.us, end.lo, end.hi), (0, 1, 3));
    }
}
