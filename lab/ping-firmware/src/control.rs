//! The 1 kHz sampler of `ping-control` (proc0) and `ping-control-local` (proc1, the link core).
//!
//! Linux requests a run with `CONTROL_NO_IPC` or `CONTROL_IPC`; the sampler then takes 60,000
//! ALARM0 periods and logs `LWC_CONTROL` with the lateness histogram's p99 and maximum. On
//! proc0 the same alarm keeps the one-second heartbeat between runs.
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use rp1_hal::timer::{Alarm, Instant32, Timer};
use rp1_rt::interrupt::{AlarmIrq, Binding, Slot};

const PERIOD_US: u32 = 1_000;
const PERIODS: u32 = 60_000;
const MAX_BOUND_US: usize = 100;
const PRIORITY: u8 = 2;

struct Request(AtomicU32);
unsafe impl rp1_proto::SharedSafe for Request {}
#[rp1_rt::shared]
static REQUEST: Request = Request(AtomicU32::new(0));

struct Samples {
    next: u32,
    mode: u32,
    count: u32,
    miss: u32,
    max: u32,
    histogram: [u32; MAX_BOUND_US + 2],
    done: bool,
}

/// The sampler on `CORE`. The image keeps it in a `static` and binds its `TIMER_0` handler to
/// [`Control::on_alarm`].
pub struct Control<const CORE: u8> {
    samples: Slot<Option<Samples>, CORE, PRIORITY>,
    alarm: Slot<Option<Alarm<0>>, CORE, PRIORITY>,
    last: AtomicU32,
    done: AtomicBool,
}

/// Record a run request from the link core; [`Control::service`] starts it.
pub fn request(mode: u32) {
    REQUEST.0.store(mode, Ordering::Release);
    rp1_rt::send_event();
}

impl<const CORE: u8> Control<CORE> {
    pub const fn new() -> Self {
        Self {
            samples: Slot::empty(),
            alarm: Slot::empty(),
            last: AtomicU32::new(0),
            done: AtomicBool::new(false),
        }
    }

    pub fn start(&'static self, mut alarm: Alarm<0>, irq: &mut Binding<AlarmIrq<0>, 26, CORE>) {
        irq.set_slot_priority::<PRIORITY, _, _>(&self.alarm);
        alarm.enable_interrupt();
        if CORE == 0 {
            alarm.try_arm(next_heartbeat()).unwrap();
        }
        self.alarm.put(alarm).ok().unwrap();
        irq.enable();
    }

    /// The body of the `TIMER_0` handler on `CORE`. On proc0 an idle sampler beats the
    /// heartbeat and re-arms it.
    pub fn on_alarm(&self) {
        self.alarm.with(|alarm| {
            alarm.clear_interrupt();
            if !self.tick(alarm) && CORE == 0 {
                rp1_rt::status::beat();
                alarm.try_arm(next_heartbeat()).unwrap();
            }
        });
    }

    fn tick(&self, alarm: &mut Alarm<0>) -> bool {
        self.samples
            .with(|samples| {
                if samples.done {
                    return false;
                }
                let now = Timer::new().now_32().ticks();
                let late = now.wrapping_sub(samples.next);
                let skipped = late / PERIOD_US;
                samples.max = samples.max.max(late);
                samples.count += 1;
                samples.miss += skipped;
                samples.histogram[(late as usize).min(MAX_BOUND_US + 1)] += 1;

                if samples.count + samples.miss >= PERIODS {
                    samples.done = true;
                } else {
                    samples.next = samples.next.wrapping_add((skipped + 1) * PERIOD_US);
                    if alarm.try_arm(Instant32::from_ticks(samples.next)).is_err() {
                        samples.miss += 1;
                        samples.done = true;
                    }
                }
                if samples.done {
                    self.done.store(true, Ordering::Relaxed);
                    rp1_rt::send_event();
                    false
                } else {
                    true
                }
            })
            .unwrap_or(false)
    }

    /// Start a requested run, or report a finished one. Called from `CORE`'s thread loop.
    pub fn service(&self) {
        let mode = REQUEST.0.load(Ordering::Acquire);
        if self.done.load(Ordering::Relaxed) || mode != self.last.load(Ordering::Relaxed) {
            self.update(mode);
        }
    }

    #[rp1_rt::cold]
    fn update(&self, mode: u32) {
        let report = self
            .samples
            .try_with(|slot| {
                let samples = slot.as_ref().filter(|samples| samples.done)?;
                let rank = (samples.count * 99).div_ceil(100);
                let mut hits = 0;
                let p99 = samples
                    .histogram
                    .iter()
                    .position(|n| {
                        hits += n;
                        hits >= rank
                    })
                    .unwrap();
                let report = (samples.mode, samples.count, samples.miss, p99, samples.max);
                *slot = None;
                self.done.store(false, Ordering::Relaxed);
                Some(report)
            })
            .flatten();
        if let Some((mode, count, miss, p99, max)) = report {
            let _ = log!(
                "LWC_CONTROL mode={mode} n={count} miss={miss} p99_us={p99} max_us={max} core={CORE} priority={PRIORITY}\n"
            );
        }
        if mode == self.last.load(Ordering::Relaxed) {
            return;
        }
        self.last.store(mode, Ordering::Relaxed);
        self.alarm.with(|alarm| {
            alarm.cancel();
            alarm.clear_interrupt();
            let next = Timer::new().now_32().ticks().wrapping_add(PERIOD_US);
            self.samples
                .try_with(|slot| {
                    assert!(slot.is_none());
                    *slot = Some(Samples {
                        next,
                        mode,
                        count: 0,
                        miss: 0,
                        max: 0,
                        histogram: [0; MAX_BOUND_US + 2],
                        done: false,
                    });
                })
                .unwrap();
            alarm.try_arm(Instant32::from_ticks(next)).unwrap();
        });
    }
}

fn next_heartbeat() -> Instant32 {
    Timer::new().now_32() + rp1_hal::timer::Duration::from_ticks(1_000_000)
}
