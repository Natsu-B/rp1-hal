//! Cycle-resolution measurements for the detached loaded fixture.
use super::{log, now};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const MASK: u32 = 0xff_ffff;
const CVR: *mut u32 = 0xe000_e018 as *mut u32;
const CYCLES_PER_US: i32 = 200;
pub const PHASES: usize = 10;
const BIN: i32 = 25;
const BINS: usize = 33;
const NO_COMPARE: u32 = u32::MAX;
static FIRST_COMPARE: AtomicU32 = AtomicU32::new(NO_COMPARE - 1);

pub fn init() {
    // The detached fixture owns SysTick and does not enable its interrupt.
    unsafe {
        (0xe000_e014 as *mut u32).write_volatile(MASK);
        CVR.write_volatile(0);
        (0xe000_e010 as *mut u32).write_volatile(5);
    }
}

#[inline(always)]
fn cycle() -> u32 {
    MASK - unsafe { CVR.read_volatile() }
}

#[derive(Clone, Copy)]
pub struct Stamp {
    pub before: u32,
    pub tick: u32,
    pub after: u32,
}

#[inline(always)]
pub fn stamp() -> Stamp {
    Stamp {
        before: cycle(),
        tick: now(),
        after: cycle(),
    }
}

#[derive(Clone, Copy)]
pub struct Edge {
    tick: u32,
    lo: u32,
    hi: u32,
}

#[rp1_rt::isram]
pub fn edge() -> Edge {
    let mut previous = stamp();
    loop {
        let next = stamp();
        if next.tick == previous.tick.wrapping_add(1) {
            return Edge {
                tick: next.tick,
                lo: previous.before,
                hi: next.after,
            };
        }
        previous = next;
    }
}

#[inline(always)]
pub fn record_alarm() {
    if FIRST_COMPARE.load(Relaxed) == NO_COMPARE {
        // TIMER ALARM1 returns the compare value written by the wait timer.
        let target = unsafe { (0x400a_c014 as *const u32).read_volatile() };
        FIRST_COMPARE.store(target, Relaxed);
    }
}

#[rp1_rt::isram]
pub fn enable_shifter(enable: *mut u32, trial: usize) {
    let reference = edge();
    delay_phase(reference, (trial / (PHASES * PHASES)) % PHASES);
    // SAFETY: the fixture owns SSIENR, with SER clear and both FIFOs empty.
    unsafe { enable.write_volatile(1) };
}

#[rp1_rt::isram]
pub fn launch(select: *mut u32, trial: usize) -> (Stamp, Edge) {
    FIRST_COMPARE.store(NO_COMPARE, Relaxed);
    let reference = edge();
    delay_phase(reference, trial % PHASES);
    let launch = stamp();
    // SAFETY: Case owns SER for the currently primed detached controller.
    unsafe { select.write_volatile(1) };
    (launch, reference)
}

#[inline(always)]
pub fn delay_phase(reference: Edge, phase: usize) {
    // Reserve a tick for call and sampling overhead so all ten offsets differ.
    let offset = 200 + phase as u32 * 20;
    while (cycle().wrapping_sub(reference.hi) & MASK) < offset {
        core::hint::spin_loop();
    }
}

#[unsafe(link_section = ".shared")]
static OBSERVER: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

pub fn publish(edge: Edge, busy: Stamp) {
    for (word, value) in OBSERVER
        .iter()
        .zip([edge.tick, edge.lo, edge.hi, busy.before, busy.tick])
    {
        word.store(value, Relaxed);
    }
}

fn signed_delta(end: u32, start: u32) -> i32 {
    ((end.wrapping_sub(start) << 8) as i32) >> 8
}

impl Edge {
    fn width(self) -> i32 {
        signed_delta(self.hi, self.lo)
    }
    fn midpoint(self) -> u32 {
        self.lo.wrapping_add(self.width() as u32 / 2)
    }
}

struct Group {
    n: u32,
    earliest: i32,
    latest: i32,
    sum: i32,
    uncertainty: i32,
    compare_min: i32,
    compare_max: i32,
    compared: u32,
    late: u32,
    cycles: [u16; BINS],
    phase: [u16; PHASES],
    launch: [u16; PHASES],
}

impl Group {
    const fn new() -> Self {
        Self {
            n: 0,
            earliest: i32::MAX,
            latest: i32::MIN,
            sum: 0,
            uncertainty: 0,
            compare_min: i32::MAX,
            compare_max: i32::MIN,
            compared: 0,
            late: 0,
            cycles: [0; BINS],
            phase: [0; PHASES],
            launch: [0; PHASES],
        }
    }

    fn observe(&mut self, reference: Edge, launch: Stamp, ret: Stamp) {
        let [tick, lo, hi, busy, busy_tick] = OBSERVER.each_ref().map(|word| word.load(Relaxed));
        let observer = Edge { tick, lo, hi };
        let busy_position = signed_delta(busy, observer.midpoint());
        let span = (reference.tick.wrapping_sub(tick) as i32) * CYCLES_PER_US
            + signed_delta(ret.before, reference.midpoint())
            - busy_position;
        self.n += 1;
        self.earliest = self.earliest.min(span);
        self.latest = self.latest.max(span);
        self.sum += span;
        self.uncertainty = self.uncertainty.max(reference.width() + observer.width());
        let bin = span.div_euclid(BIN).clamp(0, BINS as i32 - 1);
        self.cycles[bin as usize] += 1;
        let phase = busy_position.rem_euclid(CYCLES_PER_US) as usize / 20;
        self.phase[phase] += 1;
        let position = signed_delta(launch.after, reference.midpoint());
        self.launch[position.rem_euclid(CYCLES_PER_US) as usize / 20] += 1;
        let first = FIRST_COMPARE.load(Relaxed);
        if first != NO_COMPARE && (first.wrapping_sub(busy_tick) as i32).abs() < 16 {
            let old_compare = first.wrapping_add(1);
            let lead = (old_compare.wrapping_sub(tick) as i32) * CYCLES_PER_US - busy_position;
            self.compared += 1;
            self.compare_min = self.compare_min.min(lead);
            self.compare_max = self.compare_max.max(lead);
            // The historical 4 us witness had the legacy compare about 10 cycles after BUSY.
            self.late += u32::from((-15..=35).contains(&lead));
        }
    }

    fn report(&self, instance: u8, offset: usize) {
        log!(
            "PHASE_SWEEP instance={instance} offset={offset} n={} min={} sum={} max={} uncertainty={} compare_min={} compare_max={} compared={} late={} cycles=",
            self.n, self.earliest, self.sum, self.latest, self.uncertainty,
            self.compare_min, self.compare_max, self.compared, self.late,
        ).unwrap();
        histogram(&self.cycles);
        log!(" phase=").unwrap();
        histogram(&self.phase);
        log!(" launch=").unwrap();
        histogram(&self.launch);
        log!("\n").unwrap();
    }
}

fn histogram(values: &[u16]) {
    for (index, n) in values.iter().enumerate() {
        if index != 0 {
            log!(",").unwrap();
        }
        log!("{n}").unwrap();
    }
}

// Only proc0 thread accesses these accumulators.
#[unsafe(link_section = ".shared")]
static mut GROUPS: [[Group; PHASES]; 2] = [const { [const { Group::new() }; PHASES] }; 2];

pub fn observe(instance: u8, trial: usize, reference: Edge, launch: Stamp, ret: Stamp) {
    let groups = unsafe { &mut *(&raw mut GROUPS) };
    groups[usize::from(instance == 5)][trial % PHASES].observe(reference, launch, ret);
}

pub fn report(instance: u8) {
    let groups = unsafe { &*(&raw const GROUPS) };
    for (phase, group) in groups[usize::from(instance == 5)].iter().enumerate() {
        group.report(instance, phase * 20);
    }
}
