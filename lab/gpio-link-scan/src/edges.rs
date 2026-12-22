//! Proc1 loopbacks. Time first, park, then print the trace for verify_edges.py.
use super::*;
use core::sync::atomic::AtomicU32;
use rp1_hal::{
    Try,
    fugit::ExtU32,
    gpio::{Edge, EdgeCell, EdgeError, EdgeEvent, Edges, Event, PinIrq},
    log,
    timer::{Alarm, Deadline, Error, Instant},
};
use rp1_rt::interrupt::{self, Configurable, Priority, Slot};

const DRIVERS: u32 = (1 << 12) | (1 << 13);
const B_IN: u32 = 1 << 23;
const INTS: usize = 0x400d_0118; // PROC1_INTS
const CVR: usize = 0xe000_e018;
const MASK: u32 = 0xff_ffff;
static A: EdgeCell<22, 1> = EdgeCell::new();
static B: EdgeCell<23, 1> = EdgeCell::new();
static RAW: Slot<Option<PinIrq<23, 1>>, 1, 2> = Slot::empty();
static ALARM: Slot<Option<Alarm<1>>, 1> = Slot::empty();
static RAW_MODE: AtomicBool = AtomicBool::new(false);
static PAIR: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);
static PREEMPT: AtomicBool = AtomicBool::new(false);
static TO_HIGH: AtomicBool = AtomicBool::new(false);
static COUNT_A: AtomicU32 = AtomicU32::new(0);
static COUNT_B: AtomicU32 = AtomicU32::new(0);
static CYCLES: AtomicU32 = AtomicU32::new(0);
static WFE: AtomicU32 = AtomicU32::new(0);

// One writer per stamp. Proc1 thread mode samples only after ISR return.
struct Stamp(AtomicU32, AtomicU32);
impl Stamp {
    const fn new() -> Self {
        Self(AtomicU32::new(0), AtomicU32::new(0))
    }
    fn set(&self, t: u64) {
        self.0.store(t as u32, Relaxed);
        self.1.store((t >> 32) as u32, Relaxed);
    }
    fn get(&self) -> u64 {
        u64::from(self.0.load(Relaxed)) | (u64::from(self.1.load(Relaxed)) << 32)
    }
}
static DRIVE: Stamp = Stamp::new();
static ENTRY: Stamp = Stamp::new();
static EXIT: Stamp = Stamp::new();

fn time() -> u64 {
    Timer::new().now().ticks()
}

fn count(counter: &AtomicU32) {
    counter.store(counter.load(Relaxed).wrapping_add(1), Relaxed);
}

#[unsafe(no_mangle)]
#[rp1_rt::isram]
fn __rp1_after_wfe() {
    count(&WFE);
}

#[rp1_rt::interrupt(proc1)]
fn IO_BANK0() {
    let entry = time();
    let before = read(CVR);
    let hit = if RAW_MODE.load(Relaxed) {
        RAW.with(|irq| {
            if !irq.is_pending() {
                return false;
            }
            irq.clear();
            let _ = irq.is_pending();
            true
        })
        .unwrap_or(false)
    } else {
        B.on_interrupt()
    };
    let after = read(CVR);
    let exit = time();
    if hit {
        count(&COUNT_B);
        ENTRY.set(entry);
        EXIT.set(exit);
        CYCLES.store(before.wrapping_sub(after) & MASK, Relaxed);
        PREEMPT.store(ACTIVE.load(Relaxed), Relaxed);
    }
    if PAIR.load(Relaxed) && A.on_interrupt() {
        count(&COUNT_A);
    }
}

// ping-gpio-link's software-pended device hold. No I2C transactions.
#[rp1_rt::interrupt(proc1)]
fn I2C1() {
    ACTIVE.store(true, Relaxed);
    interrupt::free(|_| {
        let start = time();
        write(RIO + SET, 1 << 13);
        DRIVE.set(start);
        while read(INTS) & B_IN == 0 && now().wrapping_sub(start as u32) < 4 {}
        PENDING.store(
            read(INTS) & B_IN != 0 && read(INTS - 4) & B_IN == 0,
            Relaxed,
        );
    });
    wait_from(now(), 20);
    ACTIVE.store(false, Relaxed);
}

#[rp1_rt::interrupt(proc1)]
fn TIMER_1() {
    ALARM.with(|alarm| {
        if alarm.try_expired() {
            alarm.clear_interrupt();
            let reg = RIO + if TO_HIGH.load(Relaxed) { SET } else { CLR };
            let start = time();
            write(reg, 1 << 13);
            DRIVE.set(start);
        }
    });
}

type Reader<'b, const N: u8> = Edges<'b, N, 1, Configurable>;

fn empty<const N: u8>(reader: &mut Reader<'_, N>) -> bool {
    reader.try_wait() == Ok(Try::WouldBlock)
}

fn take<const N: u8>(reader: &mut Reader<'_, N>) -> Option<EdgeEvent> {
    match reader.try_wait().ok()? {
        Try::Ready(event) => Some(event),
        Try::WouldBlock => None,
    }
}

// Only the proc1 thread writes or reads this trace. Keep it off the IRQ stack.
#[derive(Clone, Copy)]
struct Row {
    fields: [u64; 8],
    event: Option<EdgeEvent>,
}
const BLANK: Row = Row {
    fields: [0; 8],
    event: None,
};

struct Trace {
    raw: [Row; 10],
    rise: [Row; 10],
    pair: [Row; 16],
    delayed: [Row; 8],
    fresh: [Row; 2],
    quiet: [Row; 2],
    wake: [Row; 2],
}
#[unsafe(link_section = ".shared")]
static mut TRACE: Trace = Trace {
    raw: [BLANK; 10],
    rise: [BLANK; 10],
    pair: [BLANK; 16],
    delayed: [BLANK; 8],
    fresh: [BLANK; 2],
    quiet: [BLANK; 2],
    wake: [BLANK; 2],
};

impl Trace {
    fn print(&self, nonce: u32) {
        for (kind, rows) in [
            ("RAW", &self.raw[..]),
            ("RISE", &self.rise),
            ("PAIR", &self.pair),
            ("DRAIN", &self.delayed),
            ("FRESH", &self.fresh),
            ("QUIET", &self.quiet),
            ("WAKE", &self.wake),
        ] {
            for (i, row) in rows.iter().enumerate() {
                let [a, b, c, d, e, f, g, h] = row.fields;
                let (at, high, cause, lost) = match row.event {
                    None => (0, 0, 0, 0),
                    Some(event) => (
                        event.at.ticks(),
                        u8::from(event.high),
                        match event.cause {
                            Edge::Rising => 1,
                            Edge::Falling => 2,
                            _ => 3,
                        },
                        event.missed_at_least,
                    ),
                };
                log!("GE {nonce} {kind} {i} {a} {b} {c} {d} {e} {f} {g} {h} {at} {high} {cause} {lost}\n").unwrap();
            }
        }
    }

    fn run(&mut self, mut p: rp1::Proc1Resources) -> Option<()> {
        let a = p.pins.gpio22.into_input();
        let b = p.pins.gpio23.into_input();
        // Same low, slow, 2 mA drivers as edge-observer. Keep both sense pads input-only.
        write(RIO + CLR, DRIVERS);
        for pin in [12, 13] {
            write(pad(pin), (INPUT | DOWN) & !OD);
        }
        write(RIO + SET + 4, DRIVERS);
        wait_from(now(), 5);
        if levels() != 0 {
            return None;
        }

        write(CVR - 4, MASK);
        write(CVR, 0);
        write(CVR - 8, 5); // SysTick free-running at clk_sys, no interrupt
        let bank = &mut p.irq.IO_BANK0;
        bank.set_priority(Priority::control::<2>());
        let device = &mut p.irq.I2C1;
        device.set_priority(Priority::control::<4>());
        device.enable();
        RAW_MODE.store(true, Relaxed);
        RAW.put(p.irq.gpio23).ok()?;
        RAW.with(|irq| {
            irq.unforce();
            irq.clear();
            irq.enable(Event::EdgeHigh);
        })?;
        bank.enable();
        for row in &mut self.raw {
            probe(device, row, None)?;
        }
        RAW.with(|irq| {
            irq.disable(Event::EdgeHigh);
            irq.clear();
        })?;
        RAW_MODE.store(false, Relaxed);
        let mut rising = B.start(b, RAW.take()?, bank, Edge::Rising).ok()?;
        for row in &mut self.rise {
            probe(device, row, Some(&mut rising))?;
        }
        device.disable();
        let (b, irq) = rising.free();
        PAIR.store(true, Relaxed);
        let mut a = A.start(a, p.irq.gpio22, bank, Edge::Both).ok()?;
        let mut b = B.start(b, irq, bank, Edge::Both).ok()?;
        let base = counts();
        for (i, row) in self.pair.iter_mut().enumerate() {
            if i == 8 {
                Timer::new().delay_polling(2_000_000.micros()).ok()?;
            }
            Timer::new()
                .delay_polling((1137 + 217 * (i % 8) as u32).micros())
                .ok()?;
            let start = drive(i % 2 == 0);
            let sample = levels();
            row.event = Some(take(&mut b)?);
            let (ca, cb) = counts();
            row.fields = [
                start,
                time(),
                sample.into(),
                (ca - base.0).into(),
                (cb - base.1).into(),
                empty(&mut b).into(),
                0,
                0,
            ];
        }
        for row in &mut self.delayed {
            row.event = Some(take(&mut a)?);
        }
        if !empty(&mut a) || !empty(&mut b) {
            return None;
        }
        let start = drive(true);
        self.fresh[0].event = Some(take(&mut a)?);
        self.fresh[1].event = Some(take(&mut b)?);
        let (ca, cb) = counts();
        let fields = [
            start,
            time(),
            levels().into(),
            (ca - base.0).into(),
            (cb - base.1).into(),
            empty(&mut a).into(),
            empty(&mut b).into(),
            0,
        ];
        for row in &mut self.fresh {
            row.fields = fields;
        }
        a.free();
        PAIR.store(false, Relaxed);
        for (mode, row) in self.quiet.iter_mut().enumerate() {
            let start = time();
            let end = start + 1000;
            let before = WFE.load(Relaxed);
            let idle = empty(&mut b);
            let result = wait(&mut b, &mut p.wait_timer, mode, end);
            row.fields = [
                start,
                end,
                time(),
                idle.into(),
                (result == Err(EdgeError::Timer(Error::Timeout))).into(),
                (WFE.load(Relaxed) - before).into(),
                empty(&mut b).into(),
                0,
            ];
        }
        ALARM.put(p.TIMER_ALARM1).ok()?;
        for (mode, row) in self.wake.iter_mut().enumerate() {
            TO_HIGH.store(mode == 1, Relaxed);
            DRIVE.set(0);
            let target = time() + 1000;
            ALARM
                .with(|alarm| {
                    alarm.clear_interrupt();
                    alarm.try_arm(Instant::from_ticks(target))?;
                    alarm.enable_interrupt();
                    Ok::<_, Error>(())
                })?
                .ok()?;
            p.irq.TIMER_1.enable();
            let before = WFE.load(Relaxed);
            let start = time();
            let result = wait(&mut b, &mut p.wait_timer, mode, target + 1000);
            let returned = time();
            p.irq.TIMER_1.disable();
            ALARM.with(|alarm| {
                alarm.disable_interrupt();
                alarm.cancel();
                alarm.clear_interrupt();
            })?;
            row.event = Some(result.ok()?);
            row.fields = [
                start,
                target,
                DRIVE.get(),
                returned,
                (WFE.load(Relaxed) - before).into(),
                empty(&mut b).into(),
                levels().into(),
                (counts().1 - base.1).into(),
            ];
        }
        b.free();
        Some(())
    }
}

fn counts() -> (u32, u32) {
    (COUNT_A.load(Relaxed), COUNT_B.load(Relaxed))
}

fn wait(
    b: &mut Reader<'_, 23>,
    timer: &mut rp1_hal::timer::WaitTimer,
    mode: usize,
    end: u64,
) -> Result<EdgeEvent, EdgeError> {
    let end = Deadline::at(Instant::from_ticks(end));
    if mode == 0 {
        b.polling().wait_until(end)
    } else {
        b.blocking(timer).wait_until(end)
    }
}

// Give the synchronizer time to settle, then sample all four ends.
fn drive(high: bool) -> u64 {
    let reg = RIO + if high { SET } else { CLR };
    let start = time();
    write(reg, DRIVERS);
    wait_from(start as u32, 5);
    start
}

fn probe(
    device: &mut rp1::proc1_irq::I2C1,
    row: &mut Row,
    mut reader: Option<&mut Reader<'_, 23>>,
) -> Option<()> {
    let before = COUNT_B.load(Relaxed);
    PENDING.store(false, Relaxed);
    PREEMPT.store(false, Relaxed);
    device.pend();
    unsafe { core::arch::asm!("dsb sy", "isb sy", options(nostack, preserves_flags)) };
    let returned = time();
    if let Some(b) = &mut reader {
        row.event = Some(take(b)?);
    }
    let clear = read(INTS) & B_IN == 0;
    write(RIO + CLR, 1 << 13);
    wait_from(now(), 5);
    let clean = clear && read(INTS) & B_IN == 0 && levels() == 0 && reader.is_none_or(empty);
    let flags = u64::from(PENDING.load(Relaxed))
        | (u64::from(PREEMPT.load(Relaxed)) << 1)
        | (u64::from(clean) << 2);
    row.fields = [
        DRIVE.get(),
        ENTRY.get(),
        EXIT.get(),
        returned,
        CYCLES.load(Relaxed).into(),
        (COUNT_B.load(Relaxed) - before).into(),
        flags,
        0,
    ];
    Some(())
}

#[entry(proc1)]
fn main1(_core: Proc1, p: rp1::Proc1Resources) -> ! {
    // Wait for the Linux request, sent after the effective DT and wiring checks. The loader
    // zeroes the lab window before each start, so any nonzero word is from this boot.
    write(MAIL + 4, 0x4750_4544);
    let nonce = loop {
        let n = read(COMMAND);
        if n != 0 {
            break n;
        }
    };
    let original = configure_inputs();
    let bias = check_bias();
    // SAFETY: one proc1 run, no ISR or proc0 access to TRACE.
    let trace = unsafe { &mut *(&raw mut TRACE) };
    let complete = bias == ALLOWED && trace.run(p).is_some();
    write(CVR - 8, 0);
    let parked = park(&original);
    log!("GE {nonce} BEGIN {bias} {parked}\n").unwrap();
    if complete {
        trace.print(nonce);
    }
    let status = if complete && parked == 0 {
        "PASS"
    } else {
        "FAIL"
    };
    log!("GE {nonce} END {status}\n").unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}
