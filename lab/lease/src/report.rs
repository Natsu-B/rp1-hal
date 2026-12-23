//! proc0's thread: the records of each trip, on UART0. Every value printed between a
//! `LEASE_TRIP` line and its `LEASE_DONE` line enters that line's `sum`.
use crate::{rp1, shared::*};
use core::sync::atomic::Ordering::Relaxed;
use rp1_hal::log;

#[cfg(not(feature = "control"))]
pub fn run() -> ! {
    loop {
        rp1_rt::wait_for_event(); // The monitor's tick wakes it.
        if SHARED.stop.load(Relaxed) != 0 {
            rp1_rt::interrupt::__primask_free(|| {
                SHARED.stopped_at.store(now(), Relaxed);
                rp1_rt::status::stop(STOP_CODE)
            })
        }
        if let Some(arm) = crate::probe::held() {
            trip(arm);
            crate::probe::release();
        }
    }
}

#[cfg(not(feature = "control"))]
fn trip(arm: u32) {
    use rp1_proto::safety::lease::Word;
    let mut sum = 0u32;
    let mut add = |values: &[u32]| {
        for &value in values {
            sum = sum.wrapping_add(value);
        }
    };
    let [record, reason, low, high] = [
        Word::TripArm,
        Word::TripReason,
        Word::TripAtLow,
        Word::TripAtHigh,
    ]
    .map(|word| link_read(word.offset()));
    let (missed, ticks) = crate::probe::kept();
    let landed = SHARED.landed.load(Relaxed);
    let landings = landed.min(LANDINGS as u32);
    add(&[arm, record, reason, low, high, missed, ticks, landings]);
    log!("LEASE_TRIP arm={arm} record={record} reason={reason} low={low} high={high} missed={missed} ticks={ticks} landings={landings}\n").unwrap();
    for index in 0..ticks {
        let row = crate::probe::row(index);
        add(&row);
        let [at, entry, lease, forced, stored, word, state] = row;
        log!("LEASE_TICK {at} {entry} {lease} {forced} {stored} {word:x} {state:x}\n").unwrap();
    }
    for index in landed - landings..landed {
        let row = &SHARED.landings[index as usize % LANDINGS];
        let row: [u32; 3] = core::array::from_fn(|i| row[i].load(Relaxed));
        add(&row);
        let [before, after, word] = row;
        log!("LEASE_LAND {before} {after} {word:x}\n").unwrap();
    }
    let e = &SHARED.episode;
    let episode = [
        &e.count,
        &e.arm,
        &e.rise[0],
        &e.rise[1],
        &e.fall[0],
        &e.fall[1],
        &e.edges,
        &e.after,
        &e.after_high,
        &e.gap,
    ]
    .map(|word| word.load(Relaxed));
    add(&episode);
    let [n, seen, rise0, rise1, fall0, fall1, edges, after, high, gap] = episode;
    log!("LEASE_EPISODE n={n} arm={seen} rise={rise0},{rise1} fall={fall0},{fall1} edges={edges} after={after} after_high={high} gap={gap}\n").unwrap();
    log!("LEASE_DONE arm={arm} sum={sum}\n").unwrap();
}

/// Five seconds after the last set-point: whether the outputs still run.
#[cfg(feature = "control")]
pub fn run() -> ! {
    let mut reported = 0;
    loop {
        rp1_rt::wait_for_event();
        let last = SHARED.target_at.load(Relaxed);
        if last == reported || now().wrapping_sub(last) < 5_000_000 {
            continue;
        }
        let edges = SHARED.episode.edges.load(Relaxed);
        let start = now();
        while now().wrapping_sub(start) < 1_000_000 {
            rp1_rt::wait_for_event();
        }
        let edges = SHARED.episode.edges.load(Relaxed).wrapping_sub(edges);
        // A client that began again meanwhile is judged after its own end.
        if SHARED.target_at.load(Relaxed) == last {
            reported = last;
            log!(
                "LEASE_CONTROL quiet_us={} enabled={} edges={edges} releases={}\n",
                now().wrapping_sub(last),
                SHARED.enabled.load(Relaxed),
                SHARED.episode.count.load(Relaxed)
            )
            .unwrap();
        }
    }
}
