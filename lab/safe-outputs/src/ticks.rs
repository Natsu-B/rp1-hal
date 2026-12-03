//! The monitor's period as TIMER sees it, before and after `platform::prepare` moves clk_sys
//! from XOSC to 200 MHz. The thread runs on the monitor's core and reads each tick's entry
//! stamp (`lab::last_tick`), so an interval is the handler's, not the thread's.
use rp1_hal::safety::lab;

/// The intervals (µs) between consecutive monitor ticks of one stretch.
#[derive(Clone, Copy)]
pub struct Intervals {
    pub ticks: u32,
    pub n: u32,
    pub min_us: u32,
    pub max_us: u32,
}

/// Watch the monitor's ticks for `us` µs, calling `each` every turn. The first interval is left
/// out: it can straddle a clock switch or begin before the watch.
pub fn watch(us: u32, mut each: impl FnMut()) -> Intervals {
    let mut out = Intervals {
        ticks: 0,
        n: 0,
        min_us: u32::MAX,
        max_us: 0,
    };
    let (mut count, mut entry) = lab::last_tick(0);
    let mut seen = 0;
    let start = crate::shared::now_us();
    while crate::shared::since(start) < us {
        each();
        let (now_count, now_entry) = lab::last_tick(0);
        if now_count == count {
            continue;
        }
        // A second tick before this turn saw the first would hide an interval.
        if now_count == count.wrapping_add(1) && seen > 0 {
            let interval = now_entry.wrapping_sub(entry);
            out.n += 1;
            out.min_us = out.min_us.min(interval);
            out.max_us = out.max_us.max(interval);
        }
        seen += 1;
        out.ticks += now_count.wrapping_sub(count);
        (count, entry) = (now_count, now_entry);
    }
    if out.n == 0 {
        out.min_us = 0;
    }
    out
}
