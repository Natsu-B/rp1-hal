//! Exercise the generated DMA handler through an ordinary declaration.
#![no_std]
#![no_main]

use core::{
    pin::pin,
    sync::atomic::{AtomicU32, Ordering},
    task::{Context, Poll, Waker},
};
use rp1_hal::{
    dma::{Channel, Error, Irq, Lease, PioFifo, PioRequests, PioTransfer},
    pac::dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE, ch, common, int::TERMINAL},
    pio::{PIOBuilder, PIOExt, Rx},
    scmi::Scmi,
    timer::{Deadline, Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

rp1_rt::bind!();

type PingWord = u32;
type Checked<T> = Result<T, &'static str>;
const OWNER: u8 = if cfg!(feature = "proc0") { 0 } else { 1 };
const CHANNEL: u8 = if cfg!(feature = "proc0") { 0 } else { 7 };
const DMA: usize = BASE + CHANNEL_BASE + CHANNEL_STRIDE * CHANNEL as usize;
const CTRL: usize = 0xf000_0000;
const IRQ40: u32 = 1 << 8;
const NVIC_ENABLE: usize = 0xe000_e104;
const NVIC_PENDING: usize = 0xe000_e204;
const CLEAR_PENDING: usize = 0xe000_e284;
const WINDOW: u32 = 1_000;
const CANARY: u8 = 0xa5;

struct Exchange {
    command: AtomicU32,
    released_at: AtomicU32,
    peer_status: AtomicU32,
}

// The command hands ownership to the peer for release and back after collection.
// Shared words use only aligned loads and stores.
unsafe impl rp1_proto::SharedSafe for Exchange {}

#[rp1_rt::shared]
static EXCHANGE: Exchange = Exchange {
    command: AtomicU32::new(0),
    released_at: AtomicU32::new(0),
    peer_status: AtomicU32::new(0),
};

// Only the IRQ40 callback writes the local measurements while subscribed.
static WAKES: AtomicU32 = AtomicU32::new(0);
static WOKE_AT: AtomicU32 = AtomicU32::new(0);
static WAKE_VECTOR: AtomicU32 = AtomicU32::new(0);

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable(&mut sys.pcie, &mut p.TIMER_ALARM0, &mut p.irq.TIMER_0).unwrap();
    #[cfg(feature = "proc0")]
    campaign!(p, &sys.clocks, Some(&sys.scmi), split, ch0);
    #[cfg(not(feature = "proc0"))]
    peer()
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    #[cfg(not(feature = "proc0"))]
    {
        let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
        campaign!(p, &clocks, None, split_wait, ch7);
    }
    #[cfg(feature = "proc0")]
    {
        let _ = (core, p);
        peer()
    }
}

macro_rules! campaign {
    ($p:ident, $clocks:expr, $scmi:expr, $split:ident, $ch:ident) => {{
        let (pio, sms) = $p.pio.$split($clocks).ok().unwrap();
        let mut dma = $p.dma.init_pio($clocks).unwrap();
        let mut ping = $p.link.open().unwrap().ping;
        let program = rp1_hal::pio::pio_asm!(
            "set x, 1",
            "mov isr, x",
            "push block",
            "hold:",
            "jmp hold"
        );
        let program = pio.install(&program.program).unwrap();
        let (_sm, rx, _tx) = PIOBuilder::from_installed_program(&program)
            .build(sms.sm0)
            .ok()
            .unwrap();
        let mut rx = rx.into_dma();
        let pool = $p.dma_pool;
        let mut lease = pool.lease(0, 16).unwrap();
        let mut rig = Rig {
            irq: $p.dma_irq,
            timer: $p.wait_timer,
            entry: program.offset(),
        };
        log!("D_DEFAULT_READY core={OWNER} hz={} quantization_us=1\n", $clocks.sys().raw());
        for run in 1..=2 {
            loop {
                let mut triggered = false;
                let _ = ping.serve(1, |word| {
                    triggered = true;
                    word
                }).unwrap();
                if triggered {
                    break;
                }
            }
            let start = tick();
            let (rows, result) = rig.run(run, &mut dma.$ch, &mut rx, &mut lease, $scmi);
            log!(
                "D_DEFAULT_END core={OWNER} run={run} rows={rows} start={start} end={} pass={} error={}\n",
                tick(),
                u8::from(result.is_ok()),
                result.err().unwrap_or("none")
            );
            if result.is_err() {
                park();
            }
        }
        park()
    }};
}
use campaign;

macro_rules! log {
    ($($arg:tt)*) => {{
        log_uart(format_args!($($arg)*)).unwrap();
    }};
}
use log;

fn log_uart(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    struct Uart;
    impl core::fmt::Write for Uart {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            const UART0: usize = 0x4003_0000;
            for byte in text.bytes() {
                if !until(10_000, || read(UART0 + 0x18) & (1 << 5) == 0) {
                    return Err(core::fmt::Error);
                }
                write(UART0, u32::from(byte));
            }
            Ok(())
        }
    }
    core::fmt::write(&mut Uart, args)
}

fn read(addr: usize) -> u32 {
    unsafe { (addr as *const u32).read_volatile() }
}

fn write(addr: usize, value: u32) {
    unsafe { (addr as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}

fn tick() -> u32 {
    Timer::new().now_32().ticks()
}

fn until(limit: u32, mut ready: impl FnMut() -> bool) -> bool {
    let start = tick();
    loop {
        let ready = ready();
        if tick().wrapping_sub(start) >= limit {
            return false;
        }
        if ready {
            return true;
        }
    }
}

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

fn peer() -> ! {
    loop {
        while EXCHANGE.command.load(Ordering::Acquire) == 0 {
            rp1_rt::wait_for_event();
        }
        write(CLEAR_PENDING, IRQ40);
        // Let the owner enter its wait before supplying the first DREQ.
        until(40, || false);
        rp1_rt::interrupt::__primask_free(|| {
            EXCHANGE.released_at.store(tick(), Ordering::Relaxed);
            write(CTRL, 1);
        });
        let mut pending = 0;
        let stopped = until(1_150, || {
            pending |= read(NVIC_PENDING) & IRQ40;
            EXCHANGE.command.load(Ordering::Acquire) == 2
        });
        let opposite = read(NVIC_ENABLE) & IRQ40 != 0 || rp1_rt::interrupt::unhandled().is_some();
        EXCHANGE.peer_status.store(
            1 | (u32::from(pending != 0) << 1) | (u32::from(!stopped || opposite) << 2),
            Ordering::Release,
        );
        EXCHANGE.command.store(0, Ordering::Release);
    }
}

fn waker() -> Waker {
    fn wake(_: *const ()) {
        let vector: u32;
        unsafe {
            core::arch::asm!("mrs {}, ipsr", out(reg) vector, options(nomem, nostack, preserves_flags));
        }
        let wakes = WAKES.load(Ordering::Relaxed);
        // The payload delivery is the measured one. The request ACK can wake the task again.
        if wakes == 0 {
            WOKE_AT.store(tick(), Ordering::Relaxed);
            WAKE_VECTOR.store(vector, Ordering::Relaxed);
        }
        WAKES.store(wakes + 1, Ordering::Release);
    }
    fn clone(data: *const ()) -> core::task::RawWaker {
        core::task::RawWaker::new(data, &VTABLE)
    }
    static VTABLE: core::task::RawWakerVTable =
        core::task::RawWakerVTable::new(clone, wake, wake, |_| {});
    // SAFETY: the callbacks use only statics. The data pointer is unused.
    unsafe { Waker::new(core::ptr::null(), &VTABLE) }
}

fn check(ok: bool, stage: &'static str) -> Checked<()> {
    ok.then_some(()).ok_or(stage)
}

fn arm() -> Checked<()> {
    check(
        read(DMA + ch::INTSIGNAL_ENA) & TERMINAL == TERMINAL,
        "terminal-arm",
    )
}

fn retired() -> Checked<()> {
    check(
        read(BASE + common::CHEN) & (1 << CHANNEL) == 0
            && read(DMA + ch::INTSTATUS) == 0
            && read(DMA + ch::INTSIGNAL_ENA) & TERMINAL == 0
            && read(CTRL + 0xe8) >> 31 == 0
            && read(CTRL + 8) & 0x0101_0101 == 0,
        "retirement",
    )
}

fn deadline() -> Deadline {
    Deadline::after(Duration::micros(WINDOW)).unwrap()
}

#[derive(Clone, Copy)]
enum Case {
    Wfe,
    Waker,
    TimeoutWfe,
    TimeoutWaker,
    Cancel,
}

impl Case {
    fn trials(self) -> u32 {
        match self {
            Self::Wfe | Self::Waker => 1_000,
            _ => 100,
        }
    }

    fn waker(self) -> bool {
        matches!(self, Self::Waker | Self::TimeoutWaker | Self::Cancel)
    }
}

struct Rig {
    irq: Irq<OWNER>,
    timer: WaitTimer,
    entry: u8,
}

#[derive(Default)]
struct Sample {
    latency: u32,
    timeout: u32,
    stop: u32,
    wakes: u32,
    pending: u32,
}

impl Rig {
    fn wait(
        &mut self,
        t: &mut PioTransfer<'_, OWNER>,
        wake: bool,
        release: bool,
    ) -> Checked<(Result<(), Error>, u32)> {
        let end = deadline();
        if !wake {
            if release {
                EXCHANGE.command.store(1, Ordering::Release);
                rp1_rt::send_event();
            }
            let result = t.wait(&self.irq, &mut self.timer, end);
            return Ok((result, tick()));
        }
        let waker = waker();
        let mut context = Context::from_waker(&waker);
        let mut completed = pin!(t.completed(&self.irq));
        check(
            completed.as_mut().poll(&mut context).is_pending(),
            "waker-first-poll",
        )?;
        if release {
            EXCHANGE.command.store(1, Ordering::Release);
            rp1_rt::send_event();
        }
        let mut observed = 0;
        let result = self.timer.wait_until(end, || {
            let wakes = WAKES.load(Ordering::Acquire);
            if observed == wakes {
                return None;
            }
            observed = wakes;
            match completed.as_mut().poll(&mut context) {
                Poll::Pending => None,
                Poll::Ready(result) => Some(result),
            }
        });
        Ok((result.unwrap_or_else(|e| Err(e.into())), tick()))
    }

    // Inlined, the raw-address check of `cargo rp1 check` joins the link page base held on one
    // path with `timeout - 1` on another. It is a may-analysis of real code, not decoded data.
    #[inline(never)]
    fn trial<I>(
        &mut self,
        case: Case,
        channel: &mut Channel<CHANNEL, PioRequests, OWNER>,
        rx: &mut PioFifo<Rx<0, I>>,
        lease: &mut Lease<'_>,
    ) -> Checked<Sample> {
        let mut sample = Sample::default();
        lease.set_len(16).map_err(|_| "guard-length")?;
        lease.as_mut_slice().fill(CANARY);
        lease.set_len(4).map_err(|_| "transfer-length")?;
        write(CTRL, 1 << 4 | 1 << 8);
        write(CTRL + 8, 0x0101_0101);
        // SM_RESTART preserves the PC, which must return to the one-word producer.
        write(CTRL + 0xdc, u32::from(self.entry));
        retired()?;
        WAKES.store(0, Ordering::Relaxed);
        let mut t = channel
            .try_start_from_pio(rx, lease)
            .map_err(|_| "transfer-start")?;
        arm()?;
        if matches!(case, Case::TimeoutWfe | Case::TimeoutWaker) {
            let start = tick();
            let (result, end) = self.wait(&mut t, case.waker(), false)?;
            sample.timeout = end.wrapping_sub(start);
            check(
                result == Err(Error::Timeout) && WAKES.load(Ordering::Acquire) == 0,
                "unstimulated-timeout",
            )?;
            arm()?;
        } else if matches!(case, Case::Cancel) {
            let start = tick();
            t.cancel_until(&mut self.timer, deadline())
                .map_err(|_| "cancel-stop")?;
            sample.stop = tick().wrapping_sub(start) + 1;
            retired()?;
            check(
                t.try_reclaim().is_ok_and(|r| r == Err(Error::Cancelled)),
                "cancel-reclaim",
            )?;
            retired()?;
            check(lease.as_slice() == [CANARY; 4], "cancel-data")?;
            t = channel
                .try_start_from_pio(rx, lease)
                .map_err(|_| "restart-after-cancel")?;
            arm()?;
        }

        let wake = case.waker();
        let (result, end) = self.wait(&mut t, wake, true)?;
        EXCHANGE.command.store(2, Ordering::Release);
        check(
            until(300, || EXCHANGE.command.load(Ordering::Acquire) == 0),
            "peer-stop",
        )?;
        let peer = EXCHANGE.peer_status.load(Ordering::Acquire);
        check(peer & 5 == 1, "peer-irq-or-observer")?;
        sample.pending = (peer >> 1) & 1;
        result.map_err(|_| "completion-wait")?;
        let observed_at = if wake {
            sample.wakes = WAKES.load(Ordering::Acquire);
            check(
                (1..=2).contains(&sample.wakes) && WAKE_VECTOR.load(Ordering::Relaxed) == 16 + 40,
                "terminal-waker",
            )?;
            WOKE_AT.load(Ordering::Relaxed)
        } else {
            end
        };
        let released_at = EXCHANGE.released_at.load(Ordering::Relaxed);
        sample.latency = observed_at.wrapping_sub(released_at).saturating_add(1);
        if !(1..=50).contains(&sample.latency) {
            log!(
                "D_DEFAULT_ANOMALY core={OWNER} release={released_at} observed={observed_at} latency={}\n",
                sample.latency
            );
            return Err("delivery-bound");
        }
        // Sample before reclaim can advance an early Ready.
        retired()?;
        check(
            t.try_reclaim().is_ok_and(|r| r.is_ok()),
            "completion-reclaim",
        )?;
        retired()?;
        check(lease.as_slice() == [1, 0, 0, 0], "completion-data")?;
        lease.set_len(16).map_err(|_| "guard-length")?;
        check(lease.as_slice()[4..] == [CANARY; 12], "guard-data")?;
        Ok(sample)
    }

    fn run<I>(
        &mut self,
        run: u32,
        channel: &mut Channel<CHANNEL, PioRequests, OWNER>,
        rx: &mut PioFifo<Rx<0, I>>,
        lease: &mut Lease<'_>,
        scmi: Option<&Scmi<Proc0>>,
    ) -> (usize, Checked<()>) {
        let cases = [
            Case::Wfe,
            Case::Waker,
            Case::TimeoutWfe,
            Case::TimeoutWaker,
            Case::Cancel,
        ];
        for (index, case) in cases.into_iter().enumerate() {
            let start = tick();
            let mut min_timeout = u32::MAX;
            let mut max = Sample::default();
            let mut executed = 0;
            for _ in 0..case.trials() {
                let mut trial = || self.trial(case, channel, rx, lease);
                let result = if let Some(scmi) = scmi {
                    let start = tick();
                    let result = scmi.deferred(&mut trial).unwrap_or(Err("scmi-scope"));
                    let elapsed = tick().wrapping_sub(start);
                    // Keep IRQ57 eligible for at least four ticks per tick deferred.
                    until(100.max(4 * elapsed), || false);
                    result.and_then(|sample| {
                        check(elapsed <= 2_100, "scmi-scope-elapsed")?;
                        Ok(sample)
                    })
                } else {
                    trial()
                };
                let sample = match result {
                    Ok(sample) => sample,
                    Err(error) => {
                        log!(
                            "D_DEFAULT_FAIL core={OWNER} run={run} seq={} executed={executed} error={error}\n",
                            index + 1
                        );
                        return (index, Err(error));
                    }
                };
                executed += 1;
                max.latency = max.latency.max(sample.latency);
                max.stop = max.stop.max(sample.stop);
                max.pending += sample.pending;
                max.wakes += sample.wakes;
                if sample.timeout != 0 {
                    min_timeout = min_timeout.min(sample.timeout.saturating_sub(1));
                    max.timeout = max.timeout.max(sample.timeout + 1);
                }
            }
            let fields = [
                u32::from(OWNER),
                run,
                index as u32 + 1,
                u32::from(CHANNEL),
                executed,
                max.wakes,
                max.pending,
                max.latency,
                if min_timeout == u32::MAX {
                    0
                } else {
                    min_timeout
                },
                max.timeout,
                max.stop,
                tick().wrapping_sub(start) + 1,
            ];
            let hash = fields.iter().fold(2_166_136_261u32, |hash, value| {
                (hash ^ value).wrapping_mul(16_777_619)
            });
            log!("D_DEFAULT_ROW");
            for field in fields {
                log!(" {field}");
            }
            log!(" {hash}\n");
        }
        (cases.len(), Ok(()))
    }
}
