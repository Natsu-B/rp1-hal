//! Same-boot SPI flush timing with an independent wire-idle observer.
#![no_std]
#![no_main]

#[cfg(not(feature = "loaded"))]
use embedded_hal::spi::SpiBus;

use core::{
    mem::offset_of,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};
use embedded_hal::spi::MODE_0;
use rp1_hal::{
    fugit::{ExtU32, RateExtU32},
    pac,
    spi::{CompletePins, Config, Controller, Error, Irq, Spi, Try},
    timer::{Deadline, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

const CORE: u8 = cfg!(feature = "proc1") as u8;

rp1_rt::bind!();

#[allow(dead_code)]
#[path = "../../irq-sweep/src/blocks.rs"]
mod blocks;
mod capture;
#[cfg(feature = "phase-sweep")]
mod cycles;
#[cfg(feature = "loaded")]
mod loaded;
mod pads;
#[path = "../../irq-sweep/src/reg.rs"]
mod reg;
#[allow(dead_code)]
#[path = "../../irq-sweep/src/sweep.rs"]
mod sweep;

macro_rules! log {
    ($($arg:tt)*) => { $crate::capture::write(core::format_args!($($arg)*)) };
}
macro_rules! mark {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::log!(concat!($fmt, " nonce=00000000\n") $(, $arg)*).unwrap()
    };
}
pub(crate) use log;
pub(crate) use mark;

#[path = "../../spi-parity/src/idle_probe.rs"]
mod idle_probe;
#[path = "../../spi-parity/src/platform_trace.rs"]
mod platform_trace;

#[cfg(not(feature = "loaded"))]
const TRIALS: usize = platform_trace::TRIALS;
const START_SWEEP: u32 = u32::from_le_bytes(*b"SPIS");
#[cfg(not(feature = "loaded"))]
const REPEAT: u32 = u32::from_le_bytes(*b"SPIR");

static RX: AtomicU32 = AtomicU32::new(0);
static FAULT: AtomicU32 = AtomicU32::new(0);
static TX: AtomicU32 = AtomicU32::new(0);
static STRAY: AtomicU32 = AtomicU32::new(0);
static ALARMS: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn now() -> u32 {
    Timer::new().now_32().ticks()
}

#[inline(always)]
fn device(dispatch: impl FnOnce() -> u32) {
    let status = dispatch();
    use pac::dw_ssi::int;
    if status & int::RXFI != 0 {
        RX.store(RX.load(Relaxed) + 1, Relaxed);
    }
    if status & !(int::RXFI | int::TXEI) != 0 {
        FAULT.store(FAULT.load(Relaxed) + 1, Relaxed);
    }
    if status & int::TXEI != 0 {
        TX.store(TX.load(Relaxed) + 1, Relaxed);
    }
    if status == 0 {
        STRAY.store(STRAY.load(Relaxed) + 1, Relaxed);
    }
}

#[inline(always)]
fn alarm() {
    #[cfg(feature = "phase-sweep")]
    cycles::record_alarm();
    // SAFETY: this wraps the generated ISR for this build's ALARM1.
    unsafe { WaitTimer::__on_interrupt::<1>() };
    ALARMS.store(ALARMS.load(Relaxed) + 1, Relaxed);
}

type Driver<const N: u8, P> = Spi<N, P, Controller, Irq<N, CORE>>;

struct Case<const N: u8, P: CompletePins<N>> {
    spi: Driver<N, P>,
    regs: *const u8,
    stats: platform_trace::Summary,
    tails: usize,
    over_16: usize,
    #[cfg(not(feature = "loaded"))]
    active_trial: bool,
    #[cfg(feature = "loaded")]
    load: loaded::Samples,
}

impl<const N: u8, P: CompletePins<N>> Case<N, P> {
    fn new(spi: Driver<N, P>, regs: *const u8) -> Self {
        Self {
            spi,
            regs,
            stats: Default::default(),
            tails: 0,
            over_16: 0,
            #[cfg(not(feature = "loaded"))]
            active_trial: true,
            #[cfg(feature = "loaded")]
            load: Default::default(),
        }
    }

    fn reg(&self, offset: usize) -> *mut u32 {
        self.regs.wrapping_add(offset).cast_mut().cast()
    }

    fn rate(&mut self, timer: &mut WaitTimer, hz: u32, sys: u32) -> Result<(), Error> {
        assert_eq!(self.spi.blocking(timer).set_frequency(hz.Hz())?.raw(), hz);
        // SAFETY: read the declared block and the platform clock registers.
        let (baud, control, threshold, id) = unsafe {
            (
                self.reg(offset_of!(pac::dw_ssi::RegisterBlock, baudr))
                    .read_volatile(),
                self.reg(offset_of!(pac::dw_ssi::RegisterBlock, ctrlr0))
                    .read_volatile(),
                self.reg(offset_of!(pac::dw_ssi::RegisterBlock, txftlr))
                    .read_volatile(),
                self.reg(offset_of!(pac::dw_ssi::RegisterBlock, idr))
                    .read_volatile(),
            )
        };
        let clock = |addr: usize| unsafe { (addr as *const u32).read_volatile() };
        assert_eq!(sys / baud, hz);
        assert_ne!(control & pac::dw_ssi::ctrlr0::SRL, 0);
        log!(
            "TAIL_REG instance={N} hz={hz} sys={sys} ctrl={:08x} div={} sel={:08x} baud={baud} ctrlr0={control:08x} txftlr={threshold:08x} id={id:08x} depth={}\n",
            clock(0x4001_8014), clock(0x4001_8018), clock(0x4001_8020), self.spi.fifo_depth()
        ).unwrap();
        Ok(())
    }

    fn flush(
        &mut self,
        timer: &mut WaitTimer,
        hz: u32,
        trial: usize,
        #[cfg(feature = "loaded")] defer: Option<&rp1_hal::scmi::Scmi<Proc0>>,
    ) -> Result<(), Error> {
        use pac::dw_ssi::sr;
        let depth = self.spi.fifo_depth();
        let burst_us = depth as u32 * (8_000_000 / hz);
        // SAFETY: this case owns the controller. SER zero primes the FIFO with
        // the shifter held, and SR remains valid for the peer-core observer.
        let select = self.reg(offset_of!(pac::dw_ssi::RegisterBlock, ser));
        let status = self.reg(offset_of!(pac::dw_ssi::RegisterBlock, sr));
        unsafe { select.write_volatile(0) };
        #[cfg(feature = "phase-sweep")]
        if defer.is_some() {
            let enable = self.reg(offset_of!(pac::dw_ssi::RegisterBlock, ssienr));
            unsafe { enable.write_volatile(0) };
            cycles::enable_shifter(enable, trial);
        }
        for word in 0..depth as u8 {
            assert_eq!(self.spi.try_write_word(word)?, Try::Ready(()));
        }
        assert_eq!(unsafe { status.read_volatile() } & sr::TFE, 0);

        let tx = TX.load(Relaxed);
        let stray = STRAY.load(Relaxed);
        let fault = FAULT.load(Relaxed);
        let alarms = ALARMS.load(Relaxed);
        let end = Deadline::after(100.millis())?;
        let window = idle_probe::arm(
            status,
            burst_us,
            #[cfg(feature = "phase-sweep")]
            trial,
        );
        let mut timed_flush = || {
            #[cfg(feature = "phase-sweep")]
            let (launch, cycle_launch) = if defer.is_some() {
                let (stamp, reference) = cycles::launch(select, trial);
                (stamp.tick, Some((reference, stamp)))
            } else {
                let launch = now();
                unsafe { select.write_volatile(1) };
                (launch, None)
            };
            #[cfg(not(feature = "phase-sweep"))]
            let launch = {
                let launch = now();
                unsafe { select.write_volatile(1) };
                launch
            };
            let start = platform_trace::begin();
            let result = self.spi.blocking(timer).flush_until(end);
            #[cfg(not(feature = "phase-sweep"))]
            let returned = platform_trace::end();
            #[cfg(feature = "phase-sweep")]
            let stamp = cycles::stamp();
            #[cfg(feature = "phase-sweep")]
            let returned = platform_trace::end_at(stamp.tick);
            #[cfg(not(feature = "phase-sweep"))]
            let timing = (launch, start, result, returned);
            #[cfg(feature = "phase-sweep")]
            let timing = (launch, start, result, returned, cycle_launch, stamp);
            timing
        };
        #[cfg(not(feature = "loaded"))]
        let (launch, start, result, returned) = timed_flush();
        #[cfg(feature = "loaded")]
        let timing = if let Some(scmi) = defer {
            let scope_start = now();
            let (timing, pending, entries) = scmi.deferred(|| {
                let entries = platform_trace::scmi_entries();
                let timing = timed_flush();
                let pending = loaded::scmi_pending();
                (timing, pending, platform_trace::scmi_entries() - entries)
            })
            .unwrap();
            self.load
                .deferred_scope(N, trial, scope_start, now(), pending, entries);
            timing
        } else {
            timed_flush()
        };
        #[cfg(all(feature = "loaded", not(feature = "phase-sweep")))]
        let (launch, start, result, returned) = timing;
        #[cfg(feature = "phase-sweep")]
        let (launch, start, result, returned, cycle_launch, stamp) = timing;
        result?;
        let (last_busy, first_idle) = idle_probe::bracket(window, returned);
        let tail_alarms = ALARMS.load(Relaxed) - alarms;
        assert_eq!(
            unsafe { status.read_volatile() } & (sr::BUSY | sr::TFE),
            sr::TFE
        );
        assert_eq!(TX.load(Relaxed) - tx, 1);
        assert_eq!(STRAY.load(Relaxed) - stray, 0);
        assert_eq!(FAULT.load(Relaxed) - fault, 0);
        let elapsed = returned.wrapping_sub(launch);
        #[cfg(not(feature = "loaded"))]
        {
            let earliest = burst_us - 1_000_000 / hz - 1;
            assert!((earliest..earliest + 100).contains(&elapsed));
        }
        #[cfg(feature = "loaded")]
        self.load.launch(elapsed);
        assert!(hz != 100_000 || tail_alarms > 0);
        self.tails += usize::from(tail_alarms != 0);
        let flush = platform_trace::Flush {
            start,
            returned,
            last_busy,
            first_idle,
            tail_alarms,
        };
        // Interleaved records identify the controller in trial % 8.
        let key = trial * 8 + usize::from(N);
        #[cfg(not(feature = "loaded"))]
        let upper = platform_trace::assess(&mut self.stats, hz, key, flush);
        #[cfg(feature = "loaded")]
        let upper = {
            let limit = if defer.is_some() { 3 } else { 16 };
            let (upper, residual) =
                platform_trace::assess_limit(&mut self.stats, hz, key, flush, limit, true);
            self.load.residual(residual);
            #[cfg(feature = "phase-sweep")]
            if let Some((reference, launch_stamp)) = cycle_launch {
                cycles::observe(N, trial, reference, launch_stamp, stamp);
            }
            upper
        };
        self.over_16 += usize::from(upper >= 17);
        for word in 0..depth as u8 {
            assert_eq!(self.spi.try_read_word::<u8>()?, Try::Ready(word));
        }
        Ok(())
    }

    #[cfg(not(feature = "loaded"))]
    fn run_flush(&mut self, timer: &mut WaitTimer, hz: u32, trial: usize) {
        if self.active_trial {
            if let Err(error) = self.flush(timer, hz, trial) {
                self.active_trial = false;
                log!("TAIL_ERROR instance={N} hz={hz} trial={trial} error={error:?}\n").unwrap();
            }
        }
    }

    #[cfg(not(feature = "loaded"))]
    fn bulk(&mut self, timer: &mut WaitTimer, hz: u32) -> Result<(), Error> {
        #[cfg(not(feature = "loaded"))]
        const TRIALS: u32 = 100;
        const FRAMES: usize = 1_000;
        let mut bus = self.spi.blocking(timer);
        assert_eq!(bus.set_frequency(hz.Hz())?.raw(), hz);
        let depth = bus.fifo_depth();
        let (rx_before, fault, stray) =
            (RX.load(Relaxed), FAULT.load(Relaxed), STRAY.load(Relaxed));
        let mut tx = [0u8; FRAMES];
        let mut received = [0u8; FRAMES];
        let mut zero = 0;
        for trial in 0..TRIALS {
            for (i, word) in tx.iter_mut().enumerate() {
                *word = (i as u8).wrapping_mul(37) ^ trial as u8;
            }
            let before = RX.load(Relaxed);
            let end = Deadline::after(100.millis())?;
            bus.transfer_until(&mut received, &tx, end)?;
            bus.flush_until(end)?;
            assert_eq!(received, tx);
            zero += u32::from(RX.load(Relaxed) == before);
        }
        let rx = RX.load(Relaxed) - rx_before;
        let limit = TRIALS * (FRAMES.div_ceil(depth.div_ceil(2)) as u32 + 2);
        log!(
            "SPI25_BULK instance={N} hz={hz} trials={TRIALS} frames={} depth={depth} rx_irq={rx} zero_rx={zero} fault={} stray={} limit={limit}\n",
            FRAMES as u32 * TRIALS, FAULT.load(Relaxed) - fault, STRAY.load(Relaxed) - stray,
        ).unwrap();
        Ok(())
    }

    #[cfg(not(feature = "loaded"))]
    fn timeout_rearm(&mut self, timer: &mut WaitTimer) -> Result<(), Error> {
        #[cfg(not(feature = "loaded"))]
        const TRIALS: u32 = 100;
        const TIMEOUT: u32 = 500;
        let select = self.reg(offset_of!(pac::dw_ssi::RegisterBlock, ser));
        let mut bus = self.spi.blocking(timer);
        assert_eq!(bus.set_frequency(1.MHz())?.raw(), 1_000_000);
        let (tx, fault, stray) = (TX.load(Relaxed), FAULT.load(Relaxed), STRAY.load(Relaxed));
        let mut min = u32::MAX;
        let mut max = 0;
        let mut missed_alarms = 0;
        let mut outside = 0;
        for _ in 0..TRIALS {
            // No slave selected means the shifter cannot satisfy the wait.
            unsafe { select.write_volatile(0) };
            let mut received = [0; 2];
            let alarms = ALARMS.load(Relaxed);
            let start = Timer::new().now();
            let end = Deadline::at(start + TIMEOUT.micros());
            assert_eq!(
                bus.transfer_until(&mut received, &[0x38u8, 0x7b], end),
                Err(Error::Timeout)
            );
            let elapsed = (Timer::new().now() - start).ticks() as u32;
            min = min.min(elapsed);
            max = max.max(elapsed);
            outside += u32::from(!(TIMEOUT..=600).contains(&elapsed));
            missed_alarms += u32::from(ALARMS.load(Relaxed) == alarms);
            assert_eq!(bus.transfer(&mut received, &[1u8, 2]), Err(Error::Busy));
            bus.try_recover()?;
            bus.transfer(&mut received, &[0x38, 0x7b])?;
            bus.flush_until(Deadline::after(100.millis())?)?;
            assert_eq!(received, [0x38, 0x7b]);
        }
        log!(
            "SPI25_TIMEOUT instance={N} timeout={TRIALS} rearm={TRIALS} min_us={min} max_us={max} outside={outside} missed_alarm={missed_alarms} tx_irq={} fault={} stray={}\n",
            TX.load(Relaxed) - tx, FAULT.load(Relaxed) - fault, STRAY.load(Relaxed) - stray,
        ).unwrap();
        Ok(())
    }

    #[cfg(not(feature = "loaded"))]
    fn report(&mut self, hz: u32, trials: usize) {
        let stats = core::mem::take(&mut self.stats);
        log!(
            "TAIL_RATE instance={N} hz={hz} trials={trials} tails={} preempted={} max_plain={} max_preempted={} failed={} ge17={} irq57={} max_residual={}\n",
            self.tails, stats.preempted, stats.max_plain, stats.max_preempted, stats.failed, self.over_16, stats.irq57, stats.max_residual,
        ).unwrap();
        self.tails = 0;
        self.over_16 = 0;
    }
}

fn pad_start(window: &str) -> pads::Pads {
    let before = pads::Pads::read();
    log!("PAD_STATE window={window} part=before{before}\n").unwrap();
    before.require_detached();
    before
}

fn pad_end(window: &str, before: &pads::Pads) {
    let after = pads::Pads::read();
    log!("PAD_STATE window={window} part=after{after}\n").unwrap();
    log!(
        "PAD_GATE window={window} equal={}\n",
        u8::from(before.unchanged(&after))
    )
    .unwrap();
    after.require_detached();
}

fn init(core: &mut Proc0, platform: rp1_hal::platform::Token) -> rp1_hal::platform::System {
    capture::init();
    let sys = platform.__prepare_before_link(core, rp1::log::init, |_| {
        pad_start("bringup");
    })
    .and_then(|prepared| prepared.start())
    .unwrap();
    log!("SPI25_PLATFORM {}\n", sys.report).unwrap();
    sys
}

#[cfg(not(feature = "proc1"))]
#[entry(proc0)]
fn main(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    #[cfg(feature = "phase-sweep")]
    cycles::init();
    let sys = init(&mut core, p.platform);
    platform_trace::install();
    p.proc1.launch(&mut core).unwrap();
    exercise(p.spi2, p.spi5, p.wait_timer, &sys.clocks, Some(&sys.scmi))
}

#[cfg(feature = "proc1")]
#[entry(proc0)]
fn main(mut core: Proc0, p: rp1::Proc0Resources) -> ! {
    let _sys = init(&mut core, p.platform);
    platform_trace::publish_host_marker(0);
    p.proc1.launch(&mut core).unwrap();
    idle_probe::observe::<{ cfg!(feature = "loaded") }>()
}

#[cfg(feature = "proc1")]
#[entry(proc1)]
fn run(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    exercise(p.spi2, p.spi5, p.wait_timer, &clocks, None)
}

fn exercise(
    spi2: rp1::Spi2Parts,
    spi5: rp1::Spi5Parts,
    mut timer: WaitTimer,
    clocks: &rp1_hal::clocks::Clocks,
    _scmi: Option<&rp1_hal::scmi::Scmi<Proc0>>,
) -> ! {
    platform_trace::wait_for_host("SPI25_AWAIT_START", START_SWEEP);
    capture::init();
    #[cfg(feature = "route-test")]
    log!("SPI25_OWNER core={CORE}\n").unwrap();

    #[cfg(not(feature = "loaded"))]
    // Preserve the platform IRQ enables while the sweep inventories both NVIC words.
    let first = rp1_rt::interrupt::__primask_free(|| {
        const ISER: usize = 0xe000_e100;
        const ICER: usize = 0xe000_e180;
        let platform = reg::rd(ISER + 4);
        assert_eq!(reg::rd(ISER), 0);
        let expected = if CORE == 0 {
            (1 << (53 - 32)) | (1 << (57 - 32))
        } else {
            0
        };
        assert_eq!(platform, expected);
        reg::wr(ICER + 4, platform);
        rp1_proto::barrier();
        let before = pad_start("sweep");
        sweep::run(sweep::SPI25);
        pad_end("sweep", &before);
        reg::wr(ISER + 4, platform);
        before
    });
    let before = pad_start("init");
    #[cfg(feature = "loaded")]
    let first = &before;
    let config = Config::new(1.MHz(), MODE_0);
    let mut spi2 = Case::new(
        spi2.init(clocks, config)
            .map_err(|error| *error.error())
            .unwrap(),
        pac::SPI2::PTR,
    );
    let mut spi5 = Case::new(
        spi5.init(clocks, config)
            .map_err(|error| *error.error())
            .unwrap(),
        pac::SPI5::PTR,
    );
    let timer = &mut timer;
    spi2.spi.blocking(timer).set_loopback(true).unwrap();
    spi5.spi.blocking(timer).set_loopback(true).unwrap();
    let sys_hz = clocks.sys().raw();

    #[cfg(feature = "loaded")]
    loaded::run(&mut spi2, &mut spi5, timer, _scmi, sys_hz);
    #[cfg(not(feature = "loaded"))]
    let parity = qualify(&mut spi2, &mut spi5, timer, sys_hz, &before);
    spi2.spi.try_cancel().unwrap();
    spi5.spi.try_cancel().unwrap();
    let last = pads::Pads::read();
    log!("PAD_STATE window=parity part=after{last}\n").unwrap();
    #[cfg(not(feature = "loaded"))]
    log!(
        "PAD_GATE window=parity equal={}\n",
        u8::from(parity.unchanged(&last))
    )
    .unwrap();
    log!(
        "PAD_GATE window=campaign equal={}\n",
        u8::from(first.unchanged(&last)),
    )
    .unwrap();
    last.require_detached();
    log!("SPI25_FINISHED\n").unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[cfg(not(feature = "loaded"))]
fn qualify<P2: CompletePins<2>, P5: CompletePins<5>>(
    spi2: &mut Case<2, P2>,
    spi5: &mut Case<5, P5>,
    timer: &mut WaitTimer,
    sys_hz: u32,
    before: &pads::Pads,
) -> pads::Pads {
    // Warm SPI2 before timing. SPI5 enables its IRQ on its first transfer.
    for hz in [1_000_000, 10_000_000] {
        let mut bus = spi2.spi.blocking(timer);
        assert_eq!(bus.set_frequency(hz.Hz()).unwrap().raw(), hz);
        let tx = [0x5au8; 1_000];
        let mut rx = [0; 1_000];
        for _ in 0..100 {
            let end = Deadline::after(100.millis()).unwrap();
            bus.transfer_until(&mut rx, &tx, end).unwrap();
            bus.flush_until(end).unwrap();
            assert_eq!(rx, tx);
        }
    }
    pad_end("init", before);
    let mut trials = [0..TRIALS, 0..TRIALS, 0..5 * TRIALS].into_iter();
    for phase in ["early", "linux", "repeat"] {
        if phase == "linux" {
            platform_trace::wait_for_linux();
            capture::init();
        }
        if phase == "repeat" {
            platform_trace::wait_for_host("TAIL_AWAIT_REPEAT", REPEAT);
            capture::init();
        }
        let before = pad_start(phase);
        log!("TAIL_BEGIN phase={phase} tick={}\n", now()).unwrap();
        inventory();
        let rates: &[u32] = if phase == "repeat" {
            &[1_000_000]
        } else {
            &[1_000_000, 100_000]
        };
        let cohort = trials.next().unwrap();
        for &hz in rates {
            spi2.rate(timer, hz, sys_hz).unwrap();
            spi5.rate(timer, hz, sys_hz).unwrap();
            for i in cohort.clone() {
                spi2.run_flush(timer, hz, i);
                spi5.run_flush(timer, hz, i);
            }
            spi2.report(hz, cohort.len());
            spi5.report(hz, cohort.len());
        }
        inventory();
        platform_trace::platform_totals();
        log!("TAIL_END phase={phase} tick={}\n", now()).unwrap();
        pad_end(phase, &before);
    }
    platform_trace::wait_for_host("SPI25_AWAIT_PARITY", u32::from_le_bytes(*b"SPIP"));
    capture::init();
    let parity = pad_start("parity");
    for (instance, result) in [
        (2, spi2.timeout_rearm(timer)),
        (5, spi5.timeout_rearm(timer)),
    ] {
        log!("SPI25_REARM_RESULT instance={instance} result={result:?}\n").unwrap();
    }
    for hz in [1_000_000, 100_000] {
        for (instance, result) in [(2, spi2.bulk(timer, hz)), (5, spi5.bulk(timer, hz))] {
            log!("SPI25_BULK_RESULT instance={instance} hz={hz} result={result:?}\n").unwrap();
        }
    }
    parity
}

fn inventory() {
    if CORE == 0 {
        platform_trace::inventory(&[21, 24], &[27]);
    } else {
        platform_trace::inventory_on_core(&[21, 24], &[27], false);
    }
}

#[cfg(not(feature = "proc1"))]
#[entry(proc1)]
fn observe(_core: Proc1, _p: rp1::Proc1Resources) -> ! {
    idle_probe::observe::<false>()
}
