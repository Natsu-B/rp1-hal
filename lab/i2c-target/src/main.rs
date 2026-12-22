//! Two-core I²C2/I²C3 target acceptance on the open-drain bench bus.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::*};
use embedded_hal::i2c::Operation;
use rp1_hal::{
    Try,
    clocks::Clocks,
    fugit::ExtU32,
    gpio::Pin,
    i2c::{
        Address7, Controller, Error, Event, I2c, Irq, Parts, Scl, Sda, Speed, TARGET_FILLER,
        Target, TargetConfig, TargetError,
    },
    log,
    pac::dw_i2c::intr::{RD_REQ, RX_FULL},
    timer::{Deadline, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();
mod boundaries;
mod observer;
mod ten_bit;

const ADDRESS: Address7 = Address7::new_const::<0x2d>();
const GENERAL_CALL: Address7 = Address7::new_const::<0>();
const ABSENT: Address7 = Address7::new_const::<0x2e>();
const TRIGGER: *mut u32 = (rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x28)) as *mut u32;
const LOAD: u32 = 0x4932_0002;
const IDLE: u32 = 0x4932_0001;
const LENGTHS: [usize; 7] = [1, 2, 7, 8, 9, 16, 64];
const TRANSFER_US: u32 = 15_000;
const QUIET_US: u32 = 2_000;
const ARM_US: u32 = 25;

type Pins<const SDA: u8, const SCL: u8> = (Pin<SDA>, Pin<SCL>);
type Wired<const N: u8, const SDA: u8, const SCL: u8, const CORE: u8> =
    Parts<N, Pins<SDA, SCL>, Irq<N, CORE>>;

#[derive(Clone, Copy)]
struct Dw(usize);

impl Dw {
    fn new(instance: u8) -> Self {
        Self(0x4007_0000 + usize::from(instance) * 0x4000)
    }

    fn read(self, offset: usize) -> u32 {
        // Each fixture owns its controller or target instance.
        unsafe { ((self.0 + offset) as *const u32).read_volatile() }
    }

    fn write(self, offset: usize, value: u32) {
        unsafe { ((self.0 + offset) as *mut u32).write_volatile(value) }
    }
}

#[unsafe(link_section = ".shared")]
static BARRIER: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
#[unsafe(link_section = ".shared")]
static REQUEST: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RX_LOW: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RD_LOW: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RX_TIMER_LOW: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RD_TIMER_LOW: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RX_ISR: Metric = Metric::new();
#[unsafe(link_section = ".shared")]
static RD_ISR: Metric = Metric::new();
#[unsafe(link_section = ".shared")]
static RX_THREAD_MAX: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RD_THREAD_MAX: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static RD_SERVICE: Metric = Metric::new();
#[unsafe(link_section = ".shared")]
static RD_THREAD_SERVICE_MAX: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static TIMEOUT: Metric = Metric::new();
#[unsafe(link_section = ".shared")]
static TARGET_STOPS: AtomicU32 = AtomicU32::new(0);
#[unsafe(link_section = ".shared")]
static ADDRESS_NACKS: AtomicU32 = AtomicU32::new(0);

struct Metric {
    count: AtomicU32,
    max: AtomicU32,
}

impl Metric {
    const fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
            max: AtomicU32::new(0),
        }
    }

    fn reset(&self) {
        self.count.store(0, Relaxed);
        self.max.store(0, Relaxed);
    }

    fn record(&self, value: u32) {
        self.max.store(self.max.load(Relaxed).max(value), Relaxed);
        self.count.store(self.count.load(Relaxed) + 1, Relaxed);
    }
}

#[inline(always)]
fn now() -> u32 {
    Timer::new().now_32().ticks()
}

#[inline(always)]
fn record_delay(metric: &Metric, entered: u32, last_clear: u32) {
    // The tick preceding a zero sample is a lower bound on assertion.
    metric.record(entered.wrapping_sub(last_clear).saturating_add(1));
}

#[inline(always)]
fn record_peak(peak: &AtomicU32, entered: u32, last_clear: u32) {
    let elapsed = entered.wrapping_sub(last_clear).saturating_add(1);
    peak.store(peak.load(Relaxed).max(elapsed), Relaxed);
}

#[inline(always)]
fn stamp(dispatch: impl FnOnce() -> u32) {
    let entered = now();
    let bits = dispatch();
    if bits & RX_FULL != 0 {
        let thread = RX_LOW.load(Relaxed);
        record_delay(&RX_ISR, entered, thread.max(RX_TIMER_LOW.load(Relaxed)));
        record_peak(&RX_THREAD_MAX, entered, thread);
    }
    if bits & RD_REQ != 0 {
        let thread = RD_LOW.load(Relaxed);
        record_delay(&RD_ISR, entered, thread.max(RD_TIMER_LOW.load(Relaxed)));
        record_peak(&RD_THREAD_MAX, entered, thread);
    }
}

fn sample(peer: u8) {
    sample_sources(peer, &RX_LOW, &RD_LOW);
}

fn sample_sources(peer: u8, rx: &AtomicU32, rd: &AtomicU32) {
    let before = now();
    // The peer status is read-only and does not clear the target's requests.
    let raw = unsafe { ((0x4007_0034 + usize::from(peer) * 0x4000) as *const u32).read_volatile() };
    if raw & RX_FULL == 0 {
        rx.store(before, Relaxed);
    }
    if raw & RD_REQ == 0 {
        rd.store(before, Relaxed);
    }
}

struct Sync {
    core: usize,
    barrier: u32,
    sequence: u32,
}

impl Sync {
    fn new(core: usize) -> Self {
        Self {
            core,
            barrier: 0,
            sequence: 0,
        }
    }

    fn meet(&mut self) {
        self.barrier += 1;
        BARRIER[self.core].store(self.barrier, Release);
        while BARRIER[1 - self.core].load(Acquire) < self.barrier {
            core::hint::spin_loop();
        }
    }

    fn ready(&mut self) {
        self.sequence += 1;
        REQUEST.store(self.sequence, Release);
    }

    fn wait_ready(&mut self, peer: u8) {
        self.sequence += 1;
        while REQUEST.load(Acquire) != self.sequence {
            sample(peer);
        }
        // Let the target arm the device wait before issuing START.
        let start = now();
        while now().wrapping_sub(start) < ARM_US {
            sample(peer);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Write,
    Read,
    Restart,
    Nack,
    Deadline,
    Filler,
    GeneralCall,
    Stretch,
}

impl Kind {
    fn count(self) -> u32 {
        match self {
            Self::Write | Self::Read => 10_000,
            Self::Restart => 1_000,
            Self::Nack | Self::Deadline | Self::Filler | Self::GeneralCall => 100,
            Self::Stretch => 1,
        }
    }
}

#[derive(Clone, Copy)]
struct Row {
    controller: u8,
    khz: u32,
    irq: bool,
    kind: Kind,
}

fn rows(controller: u8, general_call: bool, phase: u32, mut run: impl FnMut(Row)) {
    let kinds = match general_call {
        true => &[Kind::GeneralCall][..],
        false => &[
            Kind::Write,
            Kind::Read,
            Kind::Restart,
            Kind::Nack,
            Kind::Deadline,
            Kind::Filler,
            Kind::Stretch,
        ][..],
    };
    for khz in [400, 100] {
        for irq in [false, true] {
            for &kind in kinds {
                if kind == Kind::Stretch && (phase != 1 || khz != 100 || irq) {
                    continue;
                }
                run(Row {
                    controller,
                    khz,
                    irq,
                    kind,
                });
            }
        }
    }
}

fn random(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

fn stimulus(seed: &mut u32, tx: &mut [u8; 64], rx: &mut [u8; 64]) -> usize {
    let len = LENGTHS[(random(seed) % 7) as usize];
    for (out, expected) in tx[..len].iter_mut().zip(&mut rx[..len]) {
        let word = random(seed);
        *out = word as u8;
        *expected = (word >> 8) as u8;
    }
    len
}

fn row_seed(row: Row, phase: u32) -> u32 {
    0x71c2_2915
        ^ (u32::from(row.controller) << 24)
        ^ (row.khz << 8)
        ^ (u32::from(row.irq) << 7)
        ^ (phase << 4)
        ^ row.kind as u32
}

fn begin(sync: &mut Sync) {
    if sync.core == 0 {
        for metric in [&RX_ISR, &RD_ISR, &RD_SERVICE, &TIMEOUT] {
            metric.reset();
        }
        for peak in [&RX_THREAD_MAX, &RD_THREAD_MAX, &RD_THREAD_SERVICE_MAX] {
            peak.store(0, Relaxed);
        }
        TARGET_STOPS.store(0, Relaxed);
        ADDRESS_NACKS.store(0, Relaxed);
    }
    sync.meet();
}

fn finish(sync: &mut Sync, phase: u32, row: Row) {
    sync.meet();
    if sync.core == 0 && row.kind != Kind::Stretch {
        log!(
            "TARGET_ROW phase={} ctrl={} khz={} irq={} kind={} n={} stops={} nacks={} rx_n={} rx_max={} rd_n={} rd_max={} service_n={} service_max={} timeout_n={} timeout_max={} rx_thread_max={} rd_thread_max={} service_thread_max={}\n",
            phase, row.controller, row.khz, u32::from(row.irq), row.kind as u8, row.kind.count(),
            TARGET_STOPS.load(Relaxed), ADDRESS_NACKS.load(Relaxed),
            RX_ISR.count.load(Relaxed), RX_ISR.max.load(Relaxed),
            RD_ISR.count.load(Relaxed), RD_ISR.max.load(Relaxed),
            RD_SERVICE.count.load(Relaxed), RD_SERVICE.max.load(Relaxed),
            TIMEOUT.count.load(Relaxed), TIMEOUT.max.load(Relaxed),
            RX_THREAD_MAX.load(Relaxed), RD_THREAD_MAX.load(Relaxed),
            RD_THREAD_SERVICE_MAX.load(Relaxed),
        ).unwrap();
    }
}

// Share the row loops across both pin configurations to fit the SRAM image.
trait ControllerBus {
    fn set_speed(&mut self, speed: Speed);
    fn transaction(
        &mut self,
        address: Address7,
        ops: &mut [Operation<'_>],
        peer: u8,
    ) -> Result<(), Error>;
}

impl<const N: u8, P: rp1_hal::i2c::CompletePins<N>, I> ControllerBus for I2c<N, P, Controller, I> {
    fn set_speed(&mut self, speed: Speed) {
        self.polling().set_speed(speed).unwrap();
    }

    fn transaction(
        &mut self,
        address: Address7,
        ops: &mut [Operation<'_>],
        peer: u8,
    ) -> Result<(), Error> {
        let mut transfer =
            self.try_start_transaction(address, ops, Deadline::after(TRANSFER_US.micros())?)?;
        loop {
            sample(peer);
            match transfer.try_complete()? {
                Try::Ready(()) => return Ok(()),
                Try::WouldBlock => {}
            }
        }
    }
}

#[inline(never)]
fn controller_rows(
    bus: &mut dyn ControllerBus,
    instance: u8,
    sync: &mut Sync,
    phase: u32,
    general_call: bool,
) {
    let peer = 5 - instance;
    rows(instance, general_call, phase, |row| {
        begin(sync);
        bus.set_speed(if row.khz == 100 {
            Speed::Standard
        } else {
            Speed::Fast
        });
        if row.khz == 400 {
            bench_fast_timing(instance);
        }
        let mut seed = row_seed(row, phase);
        let mut tx = [0; 64];
        let mut expected = [0; 64];
        let mut rx = [0; 64];
        let mut nacks = 0;
        for trial in 0..row.kind.count() {
            let len = if row.kind == Kind::Stretch {
                expected[0] = 0xaa;
                1
            } else {
                stimulus(&mut seed, &mut tx, &mut expected)
            };
            sync.wait_ready(peer);
            if row.kind == Kind::Deadline {
                continue;
            }
            let address = match row.kind {
                Kind::Nack if trial % 2 == 0 => ABSENT,
                Kind::Nack | Kind::GeneralCall => GENERAL_CALL,
                _ => ADDRESS,
            };
            let result = match row.kind {
                Kind::Write | Kind::Nack | Kind::GeneralCall => {
                    bus.transaction(address, &mut [Operation::Write(&tx[..len])], peer)
                }
                Kind::Read | Kind::Stretch => {
                    bus.transaction(address, &mut [Operation::Read(&mut rx[..len])], peer)
                }
                Kind::Restart => bus.transaction(
                    address,
                    &mut [
                        Operation::Write(&tx[..len]),
                        Operation::Read(&mut rx[..len]),
                    ],
                    peer,
                ),
                Kind::Filler => {
                    bus.transaction(address, &mut [Operation::Read(&mut rx[..1])], peer)
                }
                Kind::Deadline => unreachable!(),
            };
            if row.kind == Kind::Nack {
                assert!(result == Err(Error::AddressNack));
                nacks += 1;
            } else {
                result.unwrap();
                if matches!(row.kind, Kind::Read | Kind::Restart | Kind::Stretch) {
                    assert!(rx[..len] == expected[..len]);
                }
                if row.kind == Kind::Filler {
                    assert!(rx[0] == TARGET_FILLER);
                }
            }
        }
        ADDRESS_NACKS.store(nacks, Relaxed);
        finish(sync, phase, row);
    });
}

fn bench_fast_timing(instance: u8) {
    use core::mem::offset_of;
    use rp1_hal::pac::dw_i2c::RegisterBlock;

    let dw = Dw::new(instance);
    // The weak pull-ups need more SDA setup margin. Preserve the 2.5 µs
    // period with 625 ns high and 1,875 ns low at 200 MHz.
    // The controller stays disabled between transactions and speed changes.
    for (register, count) in [
        (offset_of!(RegisterBlock, fs_scl_hcnt), 108),
        (offset_of!(RegisterBlock, fs_scl_lcnt), 354),
    ] {
        dw.write(register, count);
    }
}

trait TargetBus {
    fn wait(&mut self, timer: &mut WaitTimer, end: Deadline) -> Result<Event, TargetError>;
    fn poll(&mut self, end: Deadline) -> Result<Event, TargetError>;
    fn try_event(&mut self) -> Result<Try<Event>, TargetError>;
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, TargetError>;
    fn write(&mut self, bytes: &[u8]) -> Result<usize, TargetError>;
}

impl<const N: u8, P: rp1_hal::i2c::CompletePins<N>, const CORE: u8> TargetBus
    for I2c<N, P, Target, Irq<N, CORE>>
{
    fn wait(&mut self, timer: &mut WaitTimer, end: Deadline) -> Result<Event, TargetError> {
        self.blocking(timer).next_event_until(end)
    }

    fn poll(&mut self, end: Deadline) -> Result<Event, TargetError> {
        self.polling().next_event_until(end)
    }

    fn try_event(&mut self) -> Result<Try<Event>, TargetError> {
        self.try_next_event()
    }

    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, TargetError> {
        self.read(bytes)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<usize, TargetError> {
        self.write(bytes)
    }
}

fn next(
    bus: &mut dyn TargetBus,
    timer: &mut WaitTimer,
    irq: bool,
    end: Deadline,
) -> Result<Event, TargetError> {
    if irq {
        bus.wait(timer, end)
    } else {
        bus.poll(end)
    }
}

fn stretch_low_us() -> u32 {
    use rp1_hal::pac::{IO_BANK0, generated::io_bank0::RegisterBlock};

    let bank = unsafe { &*IO_BANK0::PTR.cast::<RegisterBlock>() };
    let sample = || {
        for pin in [13, 23] {
            assert!(!bank.gpio_status(pin).read().infrompad().bits());
        }
    };
    // Bound the interval between the first and last low samples.
    sample();
    let start = now();
    loop {
        let elapsed = now().wrapping_sub(start);
        sample();
        if elapsed > 100 {
            return elapsed - 1;
        }
    }
}

#[inline(never)]
fn target_rows(
    bus: &mut dyn TargetBus,
    instance: u8,
    timer: &mut WaitTimer,
    sync: &mut Sync,
    phase: u32,
    general_call: bool,
) {
    rows(5 - instance, general_call, phase, |row| {
        begin(sync);
        let mut seed = row_seed(row, phase);
        let mut tx = [0; 64];
        let mut reply = [0; 64];
        let mut rx = [0; 64];
        let mut stops = 0;
        let mut stretch_us = 0;
        for i in 0..row.kind.count() {
            let len = if row.kind == Kind::Stretch {
                reply[0] = 0xaa;
                1
            } else {
                stimulus(&mut seed, &mut tx, &mut reply)
            };
            sync.ready();
            if matches!(row.kind, Kind::Deadline | Kind::Nack) {
                let end = Deadline::after(QUIET_US.micros()).unwrap();
                assert!(next(bus, timer, row.irq, end) == Err(TargetError::Timeout));
                let returned = Timer::new().now();
                assert!(returned >= end.instant());
                TIMEOUT.record((returned - end.instant()).ticks().try_into().unwrap());
                continue;
            }
            let end = Deadline::after(TRANSFER_US.micros()).unwrap();
            let start = if row.kind == Kind::GeneralCall {
                Event::GeneralCall
            } else {
                Event::Start
            };
            assert!(next(bus, timer, row.irq, end) == Ok(start));
            let mut event = next(bus, timer, row.irq, end).unwrap();
            if matches!(row.kind, Kind::Write | Kind::Restart | Kind::GeneralCall) {
                let mut received = 0;
                while event == Event::TransferWrite {
                    let count = bus.read(&mut rx[received..]).unwrap();
                    assert!(count > 0);
                    received += count;
                    event = next(bus, timer, row.irq, end).unwrap();
                }
                if rx[..received] != tx[..len] {
                    log!(
                        "TARGET_WRITE_MISMATCH ctrl={} kind={} trial={} received={} expected={} event={:?}\n",
                        row.controller, row.kind as u8, i, received, len, event
                    ).unwrap();
                    panic!("target write mismatch");
                }
                if row.kind == Kind::Restart {
                    assert!(event == Event::Restart);
                    event = next(bus, timer, row.irq, end).unwrap();
                }
            }
            if matches!(
                row.kind,
                Kind::Read | Kind::Restart | Kind::Filler | Kind::Stretch
            ) {
                let mut queued = 0;
                let mut offered = false;
                while event == Event::TransferRead {
                    offered = true;
                    let thread = RD_LOW.load(Relaxed);
                    let last_clear = thread.max(RD_TIMER_LOW.load(Relaxed));
                    if row.kind == Kind::Filler {
                        let result = if i % 2 == 0 {
                            bus.write(&[]).map(|_| Event::Stop)
                        } else {
                            next(bus, timer, row.irq, end)
                        };
                        assert!(result == Err(TargetError::ReadUnanswered));
                    } else {
                        if row.kind == Kind::Stretch {
                            stretch_us = stretch_low_us();
                        }
                        assert!(queued < len);
                        let count = bus.write(&reply[queued..len]).unwrap();
                        assert!(count > 0);
                        queued += count;
                    }
                    let released = now();
                    record_delay(&RD_SERVICE, released, last_clear);
                    record_peak(&RD_THREAD_SERVICE_MAX, released, thread);
                    event = next(bus, timer, row.irq, end).unwrap();
                }
                assert!(offered);
                if row.kind != Kind::Filler {
                    assert!(queued == len);
                }
            }
            assert!(event == Event::Stop);
            stops += 1;
        }
        if row.kind == Kind::Stretch {
            log!(
                "TARGET_STRETCH phase={} ctrl={} scl_low_us={} stops={} service_us={}\n",
                phase,
                row.controller,
                stretch_us,
                stops,
                RD_SERVICE.max.load(Relaxed)
            )
            .unwrap();
        }
        TARGET_STOPS.store(stops, Relaxed);
        finish(sync, phase, row);
    });
}

fn direction<const N: u8, const SDA: u8, const SCL: u8, const CORE: u8>(
    mut parts: Wired<N, SDA, SCL, CORE>,
    clocks: &Clocks,
    timer: &mut WaitTimer,
    sync: &mut Sync,
    phase: u32,
    controller: bool,
) -> Wired<N, SDA, SCL, CORE>
where
    Pin<SDA>: Sda<N>,
    Pin<SCL>: Scl<N>,
{
    for general_call in [false, true] {
        parts = if controller {
            let mut bus = parts
                .init(clocks, Speed::Standard)
                .map_err(|e| *e.error())
                .unwrap();
            bus.polling().set_speed(Speed::Fast).unwrap();
            bench_fast_timing(N);
            boundaries::controller(N, sync, general_call);
            controller_rows(&mut bus, N, sync, phase, general_call);
            bus.try_free().map_err(|e| *e.error()).unwrap()
        } else {
            let config = TargetConfig::new(ADDRESS)
                .unwrap()
                .with_general_call(general_call);
            let mut bus = parts
                .init_target(clocks, config)
                .map_err(|e| *e.error())
                .unwrap();
            target_registers(N, phase, general_call);
            boundaries::target(&mut bus, N, sync, phase, general_call);
            target_rows(&mut bus, N, timer, sync, phase, general_call);
            bus.free_polling_until(Deadline::after(10_000.micros()).unwrap())
                .map_err(|e| *e.error())
                .unwrap()
        };
        sync.meet();
    }
    ten_bit::run(parts, clocks, sync, phase, controller)
}

fn trigger(value: u32) {
    while unsafe { TRIGGER.read_volatile() } != value {
        core::hint::spin_loop();
    }
}

#[inline(never)]
fn target_registers(instance: u8, phase: u32, general_call: bool) {
    use core::mem::offset_of;
    use rp1_hal::pac::dw_i2c::RegisterBlock;

    let base = 0x4007_0000 + usize::from(instance) * 0x4000;
    let read = |offset| unsafe { ((base + offset) as *const u32).read_volatile() };
    log!(
        "TARGET_REGS phase={} target={} gc={} con={} hold={} setup={}\n",
        phase,
        instance,
        u8::from(general_call),
        read(offset_of!(RegisterBlock, con)),
        read(offset_of!(RegisterBlock, sda_hold)),
        read(offset_of!(RegisterBlock, sda_setup)),
    )
    .unwrap();
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .ok()
        .unwrap();
    unsafe { TRIGGER.write_volatile(0) };
    p.proc1.launch(&mut core).unwrap();
    let mut sync = Sync::new(0);
    let mut parts = p.i2c2;
    let mut observer = observer::Observer::new(p.TIMER_ALARM2, p.irq.TIMER_2.into_line());
    for (phase, value) in [(0, IDLE), (1, LOAD)] {
        log!("TARGET_AWAIT phase={}\n", phase).unwrap();
        trigger(value);
        assert!(sys.clocks.sys().raw() == 200_000_000);
        let before = sys.scmi.stats().requests;
        log!("TARGET_BEGIN phase={} requests={}\n", phase, before).unwrap();
        observer.start();
        parts = direction(
            parts,
            &sys.clocks,
            &mut p.wait_timer,
            &mut sync,
            phase,
            true,
        );
        observer.stop();
        RX_TIMER_LOW.store(0, Relaxed);
        RD_TIMER_LOW.store(0, Relaxed);
        parts = direction(
            parts,
            &sys.clocks,
            &mut p.wait_timer,
            &mut sync,
            phase,
            false,
        );
        log!(
            "TARGET_DONE phase={} requests={}\n",
            phase,
            sys.scmi.stats().requests
        )
        .unwrap();
    }
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, 10_000.micros()).unwrap();
    let mut sync = Sync::new(1);
    let mut parts = p.i2c3;
    for phase in [0, 1] {
        for controller in [false, true] {
            parts = direction(
                parts,
                &clocks,
                &mut p.wait_timer,
                &mut sync,
                phase,
                controller,
            );
        }
    }
    loop {
        rp1_rt::wait_for_event();
    }
}
