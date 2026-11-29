//! Clock-summary workload cohorts, with both SPI controllers on proc0.
use super::{Case, CompletePins, WaitTimer, capture, log, now, pad_end, pad_start, platform_trace};
use rp1_hal::platform::{self, Pcie};

const HZ: u32 = 1_000_000;
const TRIALS: usize = 9_000;
const GAP_US: u32 = 3_000;
include!(concat!(env!("OUT_DIR"), "/launch_window.rs"));

#[derive(Default)]
pub(super) struct Samples {
    hist: [u32; 18],
    pending: u32,
    entries: u32,
    scope_max: u32,
    launch_min: Option<u32>,
    launch_max: u32,
    launch_outside: u32,
}

impl Samples {
    pub(super) fn residual(&mut self, residual: u32) {
        self.hist[residual.min(17) as usize] += 1;
    }

    pub(super) fn launch(&mut self, elapsed: u32) {
        self.launch_min = Some(self.launch_min.map_or(elapsed, |min| min.min(elapsed)));
        self.launch_max = self.launch_max.max(elapsed);
        self.launch_outside += u32::from(!LAUNCH_WINDOW.contains(&elapsed));
    }

    pub(super) fn deferred_scope(
        &mut self,
        instance: u8,
        trial: usize,
        start: u32,
        end: u32,
        pending: bool,
        entries: u32,
    ) {
        self.entries += entries;
        self.scope_max = self.scope_max.max(end.wrapping_sub(start));
        if pending {
            if self.pending == 0 {
                log!("LOAD_PENDING instance={instance} trial={trial} start={start} end={end}\n")
                    .unwrap();
            }
            self.pending += 1;
        }
    }
}

pub(super) fn scmi_pending() -> bool {
    // Disabled NVIC lines still latch a request.
    unsafe { (0xe000_e204 as *const u32).read_volatile() & (1 << (57 - 32)) != 0 }
}

fn report<const N: u8, P: CompletePins<N>>(case: &mut Case<N, P>) {
    let stats = core::mem::take(&mut case.stats);
    let samples = core::mem::take(&mut case.load);
    log!(
        "LOAD_LAUNCH instance={N} lo={} hi={} min={} max={} outside={}\n",
        LAUNCH_WINDOW.start,
        LAUNCH_WINDOW.end,
        samples.launch_min.unwrap(),
        samples.launch_max,
        samples.launch_outside,
    )
    .unwrap();
    log!(
        "LOAD_RESULT instance={N} failed={} max_residual={} max_plain={} max_credited_raw={} irq57={} pending={} deferred_entries={} scope_max={} tails={} ge17={} hist=",
        stats.failed, stats.max_residual, stats.max_plain, stats.max_preempted, stats.irq57,
        samples.pending, samples.entries, samples.scope_max, case.tails, case.over_16,
    ).unwrap();
    case.tails = 0;
    case.over_16 = 0;
    for (value, count) in samples.hist.into_iter().enumerate() {
        if value != 0 {
            log!(",").unwrap();
        }
        log!("{count}").unwrap();
    }
    log!("\n").unwrap();
    #[cfg(feature = "phase-sweep")]
    if samples.scope_max != 0 {
        super::cycles::report(N);
    }
}

pub(super) fn run<P2: CompletePins<2>, P5: CompletePins<5>>(
    spi2: &mut Case<2, P2>,
    spi5: &mut Case<5, P5>,
    timer: &mut WaitTimer,
    pcie: Option<&Pcie>,
    sys_hz: u32,
) {
    for (mode, terminal, trigger) in [
        ("default", "SPI25_AWAIT_DEFAULT", *b"SPID"),
        ("deferred", "SPI25_AWAIT_DEFERRED", *b"SPIF"),
    ] {
        if cfg!(feature = "route-test") && mode == "deferred" {
            break;
        }
        platform_trace::wait_for_host(terminal, u32::from_le_bytes(trigger));
        capture::init();
        let before = pad_start(mode);
        log!("LOAD_CORE core={}\n", super::CORE).unwrap();
        spi2.rate(timer, HZ, sys_hz).unwrap();
        spi5.rate(timer, HZ, sys_hz).unwrap();
        super::inventory();
        let defer = if mode == "deferred" { pcie } else { None };
        let stats = pcie.map(platform::scmi_stats);
        log!(
            "LOAD_BEGIN mode={mode} tick={} entries={} requests={} duplicates={} spurious={}\n",
            now(),
            platform_trace::scmi_entries(),
            stats.as_ref().map_or(0, |counts| counts.requests),
            stats.as_ref().map_or(0, |counts| counts.duplicates),
            stats.as_ref().map_or(0, |counts| counts.spurious57)
        )
        .unwrap();
        for trial in 0..TRIALS {
            spi2.flush(timer, HZ, trial, defer).unwrap();
            // Four scopes of at most 600 us fit the SCMI budget in any 10 ms.
            pause();
            spi5.flush(timer, HZ, trial, defer).unwrap();
            pause();
        }
        let stats = pcie.map(platform::scmi_stats);
        log!(
            "LOAD_END mode={mode} tick={} entries={} requests={} duplicates={} spurious={} gap_us={GAP_US}\n",
            now(), platform_trace::scmi_entries(), stats.as_ref().map_or(0, |counts| counts.requests), stats.as_ref().map_or(0, |counts| counts.duplicates), stats.as_ref().map_or(0, |counts| counts.spurious57),
        ).unwrap();
        if super::CORE == 1 {
            log!("LOAD_OBSERVER mask_us={}\n", super::idle_probe::mask_max_us()).unwrap();
        }
        report(spi2);
        report(spi5);
        platform_trace::platform_totals();
        super::inventory();
        pad_end(mode, &before);
    }
}

fn pause() {
    let start = now();
    while now().wrapping_sub(start) < GAP_US {
        core::hint::spin_loop();
    }
}
