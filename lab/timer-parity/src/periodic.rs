//! One continuous schedule per core. Only proc0 runs the polling row.
use crate::{park, rp1};
use lab_support::status_nonce;
use rp1_hal::{
    fugit::ExtU32,
    log,
    timer::{Periodic, Timer},
};
use rp1_rt::{Proc0, Proc1, entry, interrupt};

const P: u32 = 1_000;
const TICKS: usize = 2_000;
const DELAYS: [u32; 3] = [400, 1_010, 3_300];
const INJECTIONS: usize = 10 * DELAYS.len();
const CAPACITY: usize = 2 * TICKS + 2 * INJECTIONS;

// Separate arrays avoid padding. The low timer word spans the entire few-second
// window even across wrap (all differences below use wrapping subtraction).
struct Trace {
    samples: [u32; CAPACITY],
    // A count that cannot fit is a recording failure, never truncated.
    skipped: [u8; CAPACITY],
    entered: [u32; INJECTIONS],
    totals: Totals,
}

#[unsafe(link_section = ".shared")]
static mut TRACE: Trace = Trace {
    samples: [0; CAPACITY],
    skipped: [0; CAPACITY],
    entered: [0; INJECTIONS],
    totals: Totals {
        ticks: 0,
        injections: 0,
        skipped: 0,
    },
};

struct Totals {
    ticks: usize,
    injections: usize,
    skipped: u32,
}

#[entry(proc0)]
fn main0(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    let nonce = status_nonce::publish(&sys.report);
    log!(
        "PERIODIC_BOOT nonce={nonce:08x} PLAT_INIT ok=1 {}\n",
        sys.report
    )
    .unwrap();
    // SAFETY: proc1 is still in reset. All borrows end before launch.
    let trace = unsafe { &mut *(&raw mut TRACE) };
    // Periodic samples internally. Include the small construction offset in
    // the measured error by taking the external reference just before it.
    let start = Timer::new().now_32().ticks();
    let ticks = Periodic::new(p.wait_timer, P.micros()).ok();
    if trace.run(nonce, 0, start, ticks).is_none() {
        end(nonce, &trace.totals, false);
    }
    p.proc1.launch(&mut core).unwrap();
    park()
}

#[interrupt(proc1)]
fn TIMER_1() {
    // SAFETY: proc1 owns ALARM1 exclusively for this periodic wait.
    unsafe { Periodic::on_interrupt::<1>() }
}

#[entry(proc1)]
fn main1(_core: Proc1, p: rp1::Proc1Resources) -> ! {
    // SAFETY: proc0 published the nonce and retired the trace before launch.
    let nonce = unsafe { status_nonce::WORD.read_volatile() };
    let trace = unsafe { &mut *(&raw mut TRACE) };
    let start = Timer::new().now_32().ticks();
    // SAFETY: TIMER_1 above forwards every entry to the matching dispatcher.
    let ticks = unsafe { Periodic::from_alarm(p.periodic, p.irq.TIMER_1, P.micros()) }.ok();
    let complete = trace.run(nonce, 1, start, ticks).is_some();
    end(nonce, &trace.totals, complete)
}

fn end(nonce: u32, totals: &Totals, complete: bool) -> ! {
    let result = if complete { "PASS" } else { "FAIL" };
    log!(
        "PERIODIC_FW_END nonce={nonce:08x} ticks={} injections={} skipped={} result={result}\n",
        totals.ticks,
        totals.injections,
        totals.skipped
    )
    .unwrap();
    park()
}

impl Trace {
    fn run(&mut self, nonce: u32, core: u8, start: u32, ticks: Option<Periodic>) -> Option<()> {
        let mut ticks = ticks?;
        let timer = Timer::new();
        let phases = if core == 0 { 2 } else { 1 };
        let base = phases * TICKS;
        for i in 0..base + 2 * INJECTIONS {
            // Alternate a delayed wait and an undisturbed recovery tick.
            if i >= base && i % 2 == 0 {
                let j = (i - base) / 2;
                timer
                    .delay_polling(DELAYS[j % DELAYS.len()].micros())
                    .ok()?;
                self.totals.injections += 1;
                self.entered[j] = timer.now_32().ticks();
            }
            let count = if (TICKS..base).contains(&i) {
                ticks.polling().wait()
            } else {
                ticks.wait()
            }
            .ok()?;
            self.samples[i] = timer.now_32().ticks();
            self.skipped[i] = count.try_into().ok()?;
            self.totals.ticks += 1;
            self.totals.skipped += u32::from(self.skipped[i]);
        }

        self.report(nonce, core, start, phases);
        Some(())
    }

    fn report(&self, nonce: u32, core: u8, start: u32, phases: usize) {
        let mut n = 0;
        let mut observed = 0;
        for (row, mode) in ["irq", "poll"].iter().take(phases).enumerate() {
            let mut min = i32::MAX;
            let mut max = i32::MIN;
            let mut last = 0;
            let mut sum = 0;
            let mut mismatches = 0;
            let first = observed;
            for i in row * TICKS..(row + 1) * TICKS {
                let elapsed = self.samples[i].wrapping_sub(start);
                let count = u32::from(self.skipped[i]);
                sum += count;
                n += 1 + count;
                last = elapsed as i32 - (n * P) as i32;
                min = min.min(last);
                max = max.max(last);
                // This second schedule advances only from timer observations.
                let due = elapsed / P;
                mismatches += u32::from(due != observed + 1 + count);
                observed = due;
            }
            let expected = observed as i32 - first as i32 - TICKS as i32;
            log!("PERIODIC_PHASE nonce={nonce:08x} core={core} mode={mode} start={start} period_us={P} ticks={TICKS} min_us={min} max_us={max} last_us={last} skipped={sum} expected={expected} mismatches={mismatches}\n").unwrap();
        }
        for j in 0..INJECTIONS {
            let i = phases * TICKS + 2 * j;
            let delay = DELAYS[j % DELAYS.len()];
            let entered = self.entered[j].wrapping_sub(start);
            let sample = self.samples[i].wrapping_sub(start);
            let next = self.samples[i + 1].wrapping_sub(start);
            let count = u32::from(self.skipped[i]);
            let recovery = u32::from(self.skipped[i + 1]);
            let expected = (sample / P) as i32 - observed as i32 - 1;
            observed = next / P;
            n += 1 + count;
            let phase = sample as i32 - (n * P) as i32;
            n += 1 + recovery;
            log!("PERIODIC_SKIP nonce={nonce:08x} core={core} i={j} delay_us={delay} entered_us={entered} sample_us={sample} skipped={count} expected={expected} phase_us={phase} next_us={next} next_skipped={recovery}\n").unwrap();
        }
    }
}
