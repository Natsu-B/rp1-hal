//! Counted completion delivery on one core with a read-only terminal observer on its peer.
#![no_std]
#![no_main]

mod observe;

use core::{
    future::Future,
    pin::pin,
    task::{Context, Poll},
};
use rp1_hal::{
    dma::{
        BusAddr, Channel, Error, Irq, Lease, PioFifo, PioRequests, PioTransfer, PioTx, Transfer,
    },
    pac::dw_axi_dmac::{BASE, ch, common, int},
    pio::{InstalledProgram, PIOBuilder, PIOExt, Rx, UninitStateMachine},
    platform::Pcie,
    timer::{Deadline, Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

use observe::{observe_irq, read, tick, write};

macro_rules! log {
    ($($arg:tt)*) => { write_log(format_args!($($arg)*)) };
}

fn write_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    use core::fmt::Write;

    struct Uart;
    impl Write for Uart {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            // The declaring core is the only UART0 writer during this campaign.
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

    Uart.write_fmt(args)
}

rp1_rt::bind!();

type PingWord = u32;
type Checked<T> = Result<T, &'static str>;
type Dma<const N: u8> = Channel<N, PioRequests>;
const OWNER: u8 = if cfg!(feature = "proc0") { 0 } else { 1 };
const NORMAL: u32 = if cfg!(feature = "diagnostic") {
    16
} else {
    1_000
};
const RECOVERY: u32 = if cfg!(feature = "diagnostic") { 5 } else { 100 };
const WINDOW: u32 = 1_000;
const CAPACITY: usize = 1040;
const CANARY: u8 = 0xa5;
const CTRL: usize = 0xf000_0000;
const FDEBUG: usize = CTRL + 8;
const FLEVEL: usize = CTRL + 12;
const DENIED_BUS_ADDRESS: BusAddr = BusAddr(0xc0_6000_0000);
const TERMINAL: u32 = int::DMA_TFR_DONE | int::ALL_ERR | int::CH_DISABLED | int::CH_ABORTED;

#[unsafe(link_section = ".shared")]
static mut FAULT_DESTINATION: [u32; 4] = [0; 4];

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let mut sys = rp1::platform::init(&mut core, p.platform).ok().unwrap();
    p.proc1.launch(&mut core).ok().unwrap();
    rp1::link::enable(&mut sys.pcie, &mut p.TIMER_ALARM0, &mut p.irq.TIMER_0)
        .ok()
        .unwrap();

    #[cfg(feature = "proc0")]
    campaign!(&sys.clocks, Some(&sys.pcie), p);
    #[cfg(not(feature = "proc0"))]
    observe::peer()
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    #[cfg(not(feature = "proc0"))]
    {
        let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, Duration::millis(10))
            .ok()
            .unwrap();
        campaign!(&clocks, None, p);
    }
    #[cfg(feature = "proc0")]
    {
        let _ = (core, p);
        observe::peer()
    }
}

macro_rules! campaign {
    ($clocks:expr, $pcie:expr, $p:ident) => {{
        let (pio, sms) = split_pio!($p, $clocks);
        let mut dma = $p.dma.init_pio($clocks).ok().unwrap();
        let mut ping = $p.link.open().ok().unwrap().ping;
        let tx = rp1_hal::pio::pio_asm!(
            ".wrap_target",
            "pull block",
            "mov x, osr",
            "count:",
            "jmp x-- word",
            "set x, 9",
            "jmp report",
            "word:",
            "pull block",
            "mov isr, x",
            "mov x, osr",
            "set y, 1",
            "jmp x!=y invalid",
            "mov x, isr",
            "jmp count",
            "invalid:",
            "set x, 0",
            "report:",
            "mov isr, x",
            "push block",
            ".wrap",
        );
        let rx = rp1_hal::pio::pio_asm!(
            ".wrap_target",
            "set x, 1",
            "mov isr, x",
            "push block",
            ".wrap"
        );
        let tx = pio.install(&tx.program).ok().unwrap();
        let rx = pio.install(&rx.program).ok().unwrap();
        let mut rig = Rig {
            irq: $p.dma_irq,
            wait: $p.wait_timer,
            pool: $p.dma_pool,
            pcie: $pcie,
            run: 0,
            sequence: 0,
            failed_wait: None,
        };
        let mut tokens = (sms.sm0, sms.sm1, sms.sm2, sms.sm3);
        log!(
            "D_IRQ_READY core={} hz={} quantization_us=1\n",
            OWNER,
            $clocks.sys().raw()
        )
        .unwrap();
        for run in 1..=2 {
            loop {
                let mut triggered = false;
                let _ = ping
                    .serve(1, |word| {
                        triggered = true;
                        word
                    })
                    .unwrap();
                if triggered {
                    break;
                }
            }
            rig.run = run;
            rig.sequence = 0;
            let start = tick();
            let result = (|| {
                let channels: [&mut dyn CopyTrial; 8] = [
                    &mut dma.ch0,
                    &mut dma.ch1,
                    &mut dma.ch2,
                    &mut dma.ch3,
                    &mut dma.ch4,
                    &mut dma.ch5,
                    &mut dma.ch6,
                    &mut dma.ch7,
                ];
                if !cfg!(feature = "signal-probe") {
                    rig.copies(channels)?;
                }
                let (sm0, sm1, sm2, sm3) = tokens;
                let sm0 = rig.sm(sm0, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm1 = rig.sm(sm1, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm2 = rig.sm(sm2, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm3 = rig.sm(sm3, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let (sm0, sm1) = rig.pair(sm0, sm1, &rx, &mut dma.ch0, &mut dma.ch7)?;
                Ok::<_, &'static str>((sm0, sm1, sm2, sm3))
            })();
            #[cfg(feature = "signal-probe")]
            {
                let [disabled, active, chen] = observe::signal_readback();
                log!("D_IRQ_SIGNAL disabled={disabled:08x} active={active:08x} chen={chen:08x}\n")
                    .unwrap();
            }
            if let Some([channel, payload, status, chen, fifo, debug, pc, control]) =
                rig.failed_wait.take()
            {
                log!(
                    "D_IRQ_WAIT ch={channel} payload={payload:08x} status={status:08x} chen={chen:08x} fifo={fifo:08x} debug={debug:08x} pc={pc:08x} ctrl={control:08x}\n"
                )
                .unwrap();
            }
            log!(
                "D_IRQ_END core={} run={run} rows={} start={start} end={} pass={} error={}\n",
                OWNER,
                rig.sequence,
                tick(),
                u8::from(result.is_ok()),
                result.as_ref().err().copied().unwrap_or("none")
            )
            .unwrap();
            tokens = result.unwrap_or_else(|_| park());
        }
        park()
    }};
}
use campaign;

#[cfg(feature = "proc0")]
macro_rules! split_pio {
    ($p:ident, $clocks:expr) => {
        $p.pio.split($clocks).ok().unwrap()
    };
}
#[cfg(not(feature = "proc0"))]
macro_rules! split_pio {
    ($p:ident, $clocks:expr) => {
        $p.pio.split_wait($clocks).ok().unwrap()
    };
}
use split_pio;

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Blocking,
    Async,
}

trait CopyTrial {
    fn start<'t>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        dst: &'t mut Lease<'_>,
    ) -> Result<Transfer<'t>, Error>;
}

impl<const N: u8> CopyTrial for Dma<N> {
    fn start<'t>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        dst: &'t mut Lease<'_>,
    ) -> Result<Transfer<'t>, Error> {
        self.try_start(src, dst)
    }
}

trait PioTrial {
    fn start<'t>(&'t mut self, lease: &'t mut Lease<'_>) -> Result<PioTransfer<'t>, Error>;
}

struct TxTrial<'c, 'program, 'pio, const N: u8, const SM: u8, I> {
    channel: &'c mut Dma<N>,
    tx: &'c mut PioTx<'program, 'pio, SM, I>,
}

impl<const N: u8, const SM: u8, I> PioTrial for TxTrial<'_, '_, '_, N, SM, I> {
    fn start<'t>(&'t mut self, lease: &'t mut Lease<'_>) -> Result<PioTransfer<'t>, Error> {
        self.channel.try_start_to_pio(lease, self.tx)
    }
}

struct RxTrial<'c, const N: u8, const SM: u8, I> {
    channel: &'c mut Dma<N>,
    rx: &'c mut PioFifo<Rx<SM, I>>,
}

impl<const N: u8, const SM: u8, I> PioTrial for RxTrial<'_, N, SM, I> {
    fn start<'t>(&'t mut self, lease: &'t mut Lease<'_>) -> Result<PioTransfer<'t>, Error> {
        self.channel.try_start_from_pio(self.rx, lease)
    }
}

struct Rig<'a> {
    irq: Irq<OWNER>,
    wait: WaitTimer,
    pool: rp1_hal::dma::Pool<2>,
    pcie: Option<&'a Pcie>,
    run: u32,
    sequence: u32,
    failed_wait: Option<[u32; 8]>,
}

struct Trial<'a> {
    irq: &'a Irq<OWNER>,
    wait: &'a mut WaitTimer,
    end: Deadline,
    mode: Mode,
}

fn async_wait<F: Future<Output = Result<(), Error>>>(
    wait: &mut WaitTimer,
    end: Deadline,
    channel: u8,
    future: F,
) -> Result<(), Error> {
    let future = pin!(future);
    poll_terminal(wait, end, channel, future)
}

#[inline(never)]
fn poll_terminal(
    wait: &mut WaitTimer,
    end: Deadline,
    channel: u8,
    mut future: core::pin::Pin<&mut dyn Future<Output = Result<(), Error>>>,
) -> Result<(), Error> {
    let waker = observe::waker(channel);
    let mut cx = Context::from_waker(&waker);
    if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
        return result;
    }
    #[cfg(feature = "signal-probe")]
    observe::probe_active_signal(channel);
    let mut observed = 0;
    wait.wait_until(end, || {
        let wakes = observe::wakes(channel);
        if observed == wakes {
            return None;
        }
        observed = wakes;
        match future.as_mut().poll(&mut cx) {
            Poll::Pending => None,
            Poll::Ready(result) => Some(result),
        }
    })?
}

impl Trial<'_> {
    #[inline(never)]
    fn sram(&mut self, mut t: Transfer<'_>, channel: u8) -> Checked<()> {
        match self.mode {
            Mode::Blocking => check(t.wait(self.irq, self.wait, self.end).is_ok(), "copy WFE")?,
            Mode::Async => check(
                async_wait(
                    self.wait,
                    self.end,
                    channel,
                    t.terminal_notification(self.irq),
                )
                .is_ok(),
                "copy waker",
            )?,
        }
        check(
            t.try_reclaim().is_ok_and(|result| result.is_ok()),
            "copy retire",
        )
    }

    #[inline(never)]
    fn pio(
        &mut self,
        mut t: PioTransfer<'_>,
        channel: u8,
        sm: u8,
        failed_wait: &mut Option<[u32; 8]>,
    ) -> Checked<()> {
        if self.mode == Mode::Async {
            check(
                async_wait(
                    self.wait,
                    self.end,
                    channel,
                    t.terminal_notification(self.irq),
                )
                .is_ok(),
                "PIO waker",
            )?;
            // The payload registration is masked. Progress the separate PIO request ACK.
            let _ = t.try_complete();
        }
        if let Err(error) = t.wait(self.irq, self.wait, self.end) {
            *failed_wait = Some([
                u32::from(channel),
                t.terminal_status(),
                status(channel),
                read(BASE + common::CHEN),
                read(FLEVEL),
                read(FDEBUG),
                read(CTRL + 0xd8 + 0x20 * usize::from(sm)),
                read(CTRL),
            ]);
            return Err(dma_error(error));
        }
        check(
            t.try_reclaim().is_ok_and(|result| result.is_ok()),
            "PIO retire",
        )
    }
}

fn check(ok: bool, stage: &'static str) -> Checked<()> {
    ok.then_some(()).ok_or(stage)
}

fn dma<T>(result: Result<T, Error>) -> Checked<T> {
    result.map_err(dma_error)
}

#[cold]
#[inline(never)]
fn dma_error(error: Error) -> &'static str {
    match error {
        Error::Timeout => "DMA timeout",
        Error::Recovering => "DMA recovering",
        Error::Bus(_) => "DMA bus error",
        Error::Aborted => "DMA aborted",
        _ => "DMA operation",
    }
}

fn until(deadline: u32, mut ready: impl FnMut() -> bool) -> bool {
    let start = tick();
    loop {
        let ready = ready();
        if tick().wrapping_sub(start) >= deadline {
            return false;
        }
        if ready {
            return true;
        }
    }
}

fn deadline() -> Deadline {
    Deadline::after(Duration::micros(WINDOW)).unwrap()
}

fn reset_sm(sm: u8) {
    write(CTRL, 1 << (sm + 4) | 1 << (sm + 8));
    write(FDEBUG, 0x0101_0101 << sm);
}

fn reconfigure_fifo(sm: u8) {
    let shift = CTRL + 0xd4 + 0x20 * usize::from(sm);
    let original = read(shift);
    write(shift, original ^ (1 << 31));
    write(shift, original);
}

fn same(lease: &Lease<'_>, expected: u8) -> bool {
    lease.as_slice().iter().all(|&value| value == expected)
}

fn status(n: u8) -> u32 {
    read(observe::channel(n) + ch::INTSTATUS)
}

#[inline(never)]
fn retired(n: u8) -> bool {
    let observed = status(n);
    let signal = read(observe::channel(n) + ch::INTSIGNAL_ENA);
    let enabled = read(BASE + common::CHEN);
    if observed == 0 && signal & TERMINAL == 0 && enabled & (1 << n) == 0 {
        return true;
    }
    let cfg = read(BASE + common::CFG);
    let pending = read(BASE + common::INTSTATUS);
    let _ = log!(
        "D_IRQ_RETIRE ch={n} status={observed:08x} signal={signal:08x} chen={enabled:08x} cfg={cfg:08x} pending={pending:08x} at={}\n",
        tick()
    );
    false
}

fn set_len(lease: &mut Lease<'_>, words: usize) -> Checked<()> {
    dma(lease.set_len(words * 4))
}

fn tail_guard(lease: &mut Lease<'_>, used: usize) -> Checked<()> {
    dma(lease.set_len(CAPACITY))?;
    check(
        lease.as_slice()[used * 4..].iter().all(|&b| b == CANARY),
        "guard",
    )
}

fn read_marker(sm: u8) -> Option<u32> {
    // The fixture still owns this split RX FIFO during TX tests.
    (read(CTRL + 4) & (1 << (sm + 8)) == 0).then(|| read(CTRL + 0x24 + 4 * usize::from(sm)))
}

fn terminal_code(n: u8) -> u32 {
    status(n) & TERMINAL
}

fn terminal_signal(n: u8) -> u32 {
    // RP1 reads back additional bits even after the terminal signals are masked.
    read(observe::channel(n) + ch::INTSIGNAL_ENA) & TERMINAL
}

#[inline(never)]
fn scope(pcie: Option<&Pcie>, f: &mut dyn FnMut() -> Checked<()>) -> Checked<()> {
    let start = tick();
    let result = if let Some(pcie) = pcie {
        rp1_hal::platform::with_scmi_deferred(pcie, f).map_err(|_| "SCMI scope")?
    } else {
        f()
    };
    // Keep at least four ticks of SCMI service per tick of a long capture.
    let elapsed = tick().wrapping_sub(start);
    let _ = until(100.max(elapsed * 4), || false);
    result?;
    check(elapsed <= 2_100, "SCMI scope elapsed")
}

#[derive(Default)]
struct Counts {
    start: u32,
    executed: u32,
    pending: u32,
    opposite: u32,
    notifications: u32,
    wakes: u32,
    internal_ack: u32,
    paired: u32,
    bad: u32,
    max_us: u32,
    worst: [u32; 3],
    min_timeout: u32,
    max_timeout: u32,
}

impl Counts {
    fn new() -> Self {
        Self {
            start: tick(),
            ..Self::default()
        }
    }

    #[inline(never)]
    fn record(&mut self, capture: observe::Capture, mask: u8, asynchronous: bool, pio: bool) {
        self.executed += 1;
        self.pending += u32::from(capture.pending != 0);
        self.opposite += capture.other;
        self.paired += u32::from(capture.paired == u32::from(mask) && mask.count_ones() == 2);

        for n in 0..8 {
            let i = usize::from(n);
            let notices = capture.notices[i];
            let wakes = observe::wakes(n);
            self.wakes += wakes;
            if mask & (1 << n) == 0 {
                self.bad += notices + wakes + capture.acks[i];
                continue;
            }
            self.notifications += notices;
            self.internal_ack += capture.acks[i];
            let [lo, hi, arrival] = [capture.before[i], capture.after[i], capture.arrival[i]];
            let max = arrival.wrapping_sub(lo).saturating_add(1);
            let valid_bracket = hi != 0 && hi.wrapping_sub(lo) < 50 && max <= 50;
            self.bad += u32::from(
                !valid_bracket
                    || notices != 1
                    || capture.acks[i] > u32::from(pio)
                    || wakes != u32::from(asynchronous),
            );
            if max >= self.max_us {
                self.max_us = max;
                self.worst = [lo, hi, arrival];
            }
        }
    }
}

impl Rig<'_> {
    #[inline(never)]
    fn row(
        &mut self,
        label: &str,
        channel: u8,
        sm: u8,
        words: usize,
        mode: Mode,
        c: Counts,
    ) -> Checked<()> {
        let mode = if mode == Mode::Async { "async" } else { "wfe" };
        self.sequence += 1;
        let [lo, hi, isr] = c.worst;
        let elapsed = tick().wrapping_sub(c.start).saturating_add(1);
        check(elapsed <= 30_000_000, "case elapsed")?;
        let fields = [
            u32::from(OWNER),
            self.run,
            self.sequence,
            u32::from(channel),
            u32::from(sm),
            words as u32,
            c.executed,
            c.pending,
            c.opposite,
            c.notifications,
            c.wakes,
            c.internal_ack,
            c.paired,
            c.bad,
            c.max_us,
            lo,
            hi,
            isr,
            c.min_timeout,
            c.max_timeout,
            elapsed,
        ];
        let hash = label
            .bytes()
            .chain(mode.bytes())
            .map(u32::from)
            .chain(fields)
            .fold(2_166_136_261u32, |hash, value| {
                (hash ^ value).wrapping_mul(16_777_619)
            });
        log!(
            "D_IRQ_ROW core={OWNER} run={} seq={} kind={label} ch={channel} sm={sm} words={words} mode={mode} n={} pending={} opposite={} notify={} wake={} ack={} paired={} bad={} max={} lo={lo} hi={hi} isr={isr} tmin={} tmax={} elapsed={elapsed} hash={hash}\n",
            self.run, self.sequence, c.executed, c.pending, c.opposite, c.notifications, c.wakes,
            c.internal_ack, c.paired, c.bad, c.max_us, c.min_timeout, c.max_timeout
        ).unwrap();
        Ok(())
    }

    #[inline(never)]
    fn copies(&mut self, channels: [&mut dyn CopyTrial; 8]) -> Checked<()> {
        for (n, channel) in channels.into_iter().enumerate() {
            for mode in [Mode::Blocking, Mode::Async] {
                for len in [1, 257] {
                    let mut counts = Counts::new();
                    let [mut src, mut dst] = dma(self.pool.leases(CAPACITY))?;
                    for i in 0..NORMAL {
                        let byte = (i % 251) as u8;
                        dma(src.set_len(CAPACITY))?;
                        src.as_mut_slice().fill(CANARY);
                        dma(dst.set_len(CAPACITY))?;
                        dst.as_mut_slice().fill(CANARY);
                        set_len(&mut src, len)?;
                        set_len(&mut dst, len)?;
                        src.as_mut_slice().fill(byte);
                        scope(self.pcie, &mut || {
                            let capture = observe::begin(1 << n, 0, 0)?;
                            let t = dma(channel.start(&mut src, &mut dst))?;
                            Trial {
                                irq: &self.irq,
                                wait: &mut self.wait,
                                end: deadline(),
                                mode,
                            }
                            .sram(t, n as u8)?;
                            counts.record(capture.collect()?, 1 << n, mode == Mode::Async, false);
                            check(retired(n as u8), "copy proof")
                        })?;
                        check(same(&dst, byte) && same(&src, byte), "copy data")?;
                        tail_guard(&mut src, len)?;
                        tail_guard(&mut dst, len)?;
                    }
                    drop((src, dst));
                    self.row("sram", n as u8, 0, len, mode, counts)?;
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn sm<const SM: u8, I>(
        &mut self,
        token: UninitStateMachine<SM, I>,
        tx_program: &InstalledProgram<'_>,
        rx_program: &InstalledProgram<'_>,
        deep: &mut Dma<0>,
        shallow: &mut Dma<7>,
    ) -> Checked<UninitStateMachine<SM, I>> {
        let (machine, rx, tx) = PIOBuilder::from_installed_program(tx_program)
            .clock_divisor_fixed_point(4, 0)
            .build(token)
            .map_err(|_| "TX SM build")?;
        let mut tx = tx.into_dma(machine);
        for mode in [Mode::Blocking, Mode::Async] {
            for len in [1, 257] {
                self.pio_row(
                    true,
                    0,
                    SM,
                    len,
                    mode,
                    &mut TxTrial {
                        channel: deep,
                        tx: &mut tx,
                    },
                )?;
                self.pio_row(
                    true,
                    7,
                    SM,
                    len,
                    mode,
                    &mut TxTrial {
                        channel: shallow,
                        tx: &mut tx,
                    },
                )?;
            }
        }
        let (machine, tx) = tx.try_into_inner().map_err(|_| "TX held")?;
        let (token, _) = machine.uninit(rx, tx);
        let (machine, rx, tx) = PIOBuilder::from_installed_program(rx_program)
            .clock_divisor_fixed_point(4, 0)
            .build(token)
            .map_err(|_| "RX SM build")?;
        let mut rx = rx.into_dma();
        for mode in [Mode::Blocking, Mode::Async] {
            for len in [1, 257] {
                self.pio_row(
                    false,
                    0,
                    SM,
                    len,
                    mode,
                    &mut RxTrial {
                        channel: deep,
                        rx: &mut rx,
                    },
                )?;
                self.pio_row(
                    false,
                    7,
                    SM,
                    len,
                    mode,
                    &mut RxTrial {
                        channel: shallow,
                        rx: &mut rx,
                    },
                )?;
            }
        }
        let rx = rx.try_into_inner().map_err(|_| "RX held")?;
        Ok(machine.uninit(rx, tx).0)
    }

    #[inline(never)]
    fn pio_row(
        &mut self,
        tx: bool,
        channel: u8,
        sm: u8,
        len: usize,
        mode: Mode,
        bench: &mut dyn PioTrial,
    ) -> Checked<()> {
        let mut counts = Counts::new();
        let mut lease = dma(self.pool.lease(0, CAPACITY))?;
        #[cfg(feature = "signal-probe")]
        if mode == Mode::Async && len == 257 {
            observe::probe_disabled_signal(channel);
        }
        for _ in 0..NORMAL {
            dma(lease.set_len(CAPACITY))?;
            lease.as_mut_slice().fill(CANARY);
            set_len(&mut lease, len)?;
            if tx {
                for word in lease.as_mut_slice().chunks_exact_mut(4) {
                    word.copy_from_slice(&1u32.to_le_bytes());
                }
                lease.as_mut_slice()[..4].copy_from_slice(&((len - 1) as u32).to_le_bytes());
            }
            scope(self.pcie, &mut || {
                reset_sm(sm);
                if !tx {
                    reconfigure_fifo(sm);
                }
                let watch = observe::begin(1 << channel, 1 << sm, 10)?;
                let transfer = dma(bench.start(&mut lease))?;
                watch.stimulate();
                Trial {
                    irq: &self.irq,
                    wait: &mut self.wait,
                    end: deadline(),
                    mode,
                }
                .pio(transfer, channel, sm, &mut self.failed_wait)?;
                if tx {
                    let mut marker = None;
                    check(
                        until(WINDOW, || {
                            marker = read_marker(sm);
                            marker.is_some()
                        }),
                        "PIO TX drain",
                    )?;
                    check(
                        marker == Some(9)
                            && read_marker(sm).is_none()
                            && read(FLEVEL) & (0xff << (sm * 8)) == 0,
                        "TX data",
                    )?;
                }
                counts.record(watch.collect()?, 1 << channel, mode == Mode::Async, true);
                check(
                    retired(channel) && read(FDEBUG) & (0x0001_0100 << sm) == 0,
                    "PIO proof",
                )
            })?;
            if !tx {
                check(
                    lease.as_slice().chunks_exact(4).all(|w| w == [1, 0, 0, 0]),
                    "RX data",
                )?;
            }
            tail_guard(&mut lease, len)?;
        }
        drop(lease);
        self.row(if tx { "tx" } else { "rx" }, channel, sm, len, mode, counts)
    }

    #[inline(never)]
    fn pair<A, B>(
        &mut self,
        sm0: UninitStateMachine<0, A>,
        sm1: UninitStateMachine<1, B>,
        program: &InstalledProgram<'_>,
        a: &mut Dma<0>,
        b: &mut Dma<7>,
    ) -> Checked<(UninitStateMachine<0, A>, UninitStateMachine<1, B>)> {
        let (sm0, rx0, tx0) = PIOBuilder::from_installed_program(program)
            .build(sm0)
            .map_err(|_| "pair SM0")?;
        let (sm1, rx1, tx1) = PIOBuilder::from_installed_program(program)
            .build(sm1)
            .map_err(|_| "pair SM1")?;
        let (mut rx0, mut rx1) = (rx0.into_dma(), rx1.into_dma());
        let mut counts = Counts::new();
        let [mut dst0, mut dst1] = dma(self.pool.leases(4))?;
        for _ in 0..NORMAL {
            scope(self.pcie, &mut || {
                reset_sm(0);
                reset_sm(1);
                reconfigure_fifo(0);
                reconfigure_fifo(1);
                let capture = observe::begin(0x81, 3, 10)?;
                let mut t0 = dma(a.try_start_from_pio(&mut rx0, &mut dst0))?;
                let mut t1 = dma(b.try_start_from_pio(&mut rx1, &mut dst1))?;
                let end = deadline();
                {
                    let mut f0 = pin!(t0.terminal_notification(&self.irq));
                    let mut f1 = pin!(t1.terminal_notification(&self.irq));
                    let w0 = observe::waker(0);
                    let w1 = observe::waker(7);
                    let mut c0 = Context::from_waker(&w0);
                    let mut c1 = Context::from_waker(&w1);
                    check(f0.as_mut().poll(&mut c0).is_pending(), "pair arm 0")?;
                    check(f1.as_mut().poll(&mut c1).is_pending(), "pair arm 7")?;
                    capture.stimulate();
                    dma(self
                        .wait
                        .wait_until(end, || {
                            (observe::wakes(0) != 0 && observe::wakes(7) != 0).then_some(())
                        })
                        .map_err(Error::from))?;
                    check(
                        matches!(f0.as_mut().poll(&mut c0), Poll::Ready(Ok(()))),
                        "pair wake 0",
                    )?;
                    check(
                        matches!(f1.as_mut().poll(&mut c1), Poll::Ready(Ok(()))),
                        "pair wake 7",
                    )?;
                }
                for t in [&mut t0, &mut t1] {
                    let _ = t.try_complete();
                    dma(t.wait(&self.irq, &mut self.wait, end))?;
                }
                check(t0.try_reclaim().is_ok_and(|r| r.is_ok()), "pair retire 0")?;
                check(t1.try_reclaim().is_ok_and(|r| r.is_ok()), "pair retire 7")?;
                counts.record(capture.collect()?, 0x81, true, true);
                check(
                    retired(0)
                        && retired(7)
                        && dst0.as_slice() == [1, 0, 0, 0]
                        && dst1.as_slice() == [1, 0, 0, 0],
                    "pair result",
                )
            })?;
        }
        drop((dst0, dst1));
        self.row("pair", 0, 0, 1, Mode::Async, counts)?;
        self.recovery(&mut rx0, a, b)?;
        let rx0 = rx0.try_into_inner().map_err(|_| "pair held 0")?;
        let rx1 = rx1.try_into_inner().map_err(|_| "pair held 7")?;
        Ok((sm0.uninit(rx0, tx0).0, sm1.uninit(rx1, tx1).0))
    }

    #[inline(never)]
    fn recovery<I>(
        &mut self,
        rx: &mut PioFifo<Rx<0, I>>,
        rx_channel: &mut Dma<0>,
        fault_channel: &mut Dma<7>,
    ) -> Checked<()> {
        for mode in [Mode::Blocking, Mode::Async] {
            let mut counts = Counts {
                min_timeout: u32::MAX,
                ..Counts::new()
            };
            let mut dst = dma(self.pool.lease(0, 4))?;
            for _ in 0..RECOVERY {
                scope(self.pcie, &mut || {
                    reset_sm(0);
                    reconfigure_fifo(0);
                    let watch = observe::begin(1, 0, 0)?;
                    let mut t = dma(rx_channel.try_start_from_pio(rx, &mut dst))?;
                    let start = Timer::new().now();
                    let end =
                        Deadline::at(rp1_hal::timer::Instant::from_ticks(start.ticks() + 1_000));
                    let result = if mode == Mode::Async {
                        async_wait(&mut self.wait, end, 0, t.terminal_notification(&self.irq))
                    } else {
                        t.wait(&self.irq, &mut self.wait, end)
                    };
                    let elapsed = Timer::new().now().ticks().wrapping_sub(start.ticks()) as u32;
                    counts.min_timeout = counts.min_timeout.min(elapsed.saturating_sub(1));
                    counts.max_timeout = counts.max_timeout.max(elapsed + 1);
                    let idle = watch.collect()?;
                    check(
                        result == Err(Error::Timeout)
                            && idle.notices == [0; 8]
                            && idle.pending == 0
                            && idle.other == 0
                            && observe::wakes(0) == 0
                            && terminal_signal(0) == 0,
                        "timeout or stale notification",
                    )?;
                    let watch = observe::begin(1, 1, 10)?;
                    watch.stimulate();
                    Trial {
                        irq: &self.irq,
                        wait: &mut self.wait,
                        end: deadline(),
                        mode,
                    }
                    .pio(t, 0, 0, &mut self.failed_wait)?;
                    counts.record(watch.collect()?, 1, mode == Mode::Async, true);
                    check(retired(0) && dst.as_slice() == [1, 0, 0, 0], "re-arm proof")
                })?;
            }
            drop(dst);
            self.row("timeout", 0, 0, 1, mode, counts)?;
        }

        let mut cancels = Counts::new();
        let mut faults = Counts::new();
        let mut dst = dma(self.pool.lease(0, 4))?;
        let fault_dst = dma(BusAddr::from_proc((&raw mut FAULT_DESTINATION) as usize))?;
        for _ in 0..RECOVERY {
            scope(self.pcie, &mut || {
                reset_sm(0);
                reconfigure_fifo(0);
                let watch = observe::begin(1, 0, 0)?;
                dst.as_mut_slice().fill(CANARY);
                let mut t = dma(rx_channel.try_start_from_pio(rx, &mut dst))?;
                {
                    let mut future = pin!(t.terminal_notification(&self.irq));
                    let waker = observe::waker(0);
                    check(
                        future
                            .as_mut()
                            .poll(&mut Context::from_waker(&waker))
                            .is_pending(),
                        "cancel arm",
                    )?;
                }
                check(until(WINDOW - 1, || t.try_cancel().is_ok()), "cancel stop")?;
                check(
                    t.try_reclaim().is_ok_and(|r| r == Err(Error::Cancelled)),
                    "cancel proof",
                )?;
                let capture = watch.collect()?;
                check(
                    capture.notices == [0; 8]
                        && capture.pending == 0
                        && capture.other == 0
                        && retired(0)
                        && same(&dst, CANARY),
                    "cancel late IRQ or write",
                )?;
                let watch = observe::begin(1, 1, 10)?;
                let t = dma(rx_channel.try_start_from_pio(rx, &mut dst))?;
                watch.stimulate();
                Trial {
                    irq: &self.irq,
                    wait: &mut self.wait,
                    end: deadline(),
                    mode: Mode::Async,
                }
                .pio(t, 0, 0, &mut self.failed_wait)?;
                cancels.record(watch.collect()?, 1, true, true);
                check(
                    retired(0) && dst.as_slice() == [1, 0, 0, 0],
                    "cancel recovery result",
                )
            })?;
            scope(self.pcie, &mut || {
                let watch = observe::begin(1 << 7, 0, 0)?;
                // This is the same unmapped read stimulus as dma-parity.
                let mut t =
                    dma(unsafe { fault_channel.start_raw(DENIED_BUS_ADDRESS, fault_dst, 16) })?;
                dma(async_wait(
                    &mut self.wait,
                    deadline(),
                    7,
                    t.terminal_notification(&self.irq),
                ))?;
                let mut result = None;
                check(
                    until(WINDOW - 1, || {
                        result = t.try_complete();
                        result.is_some()
                    }),
                    "fault stop",
                )?;
                check(
                    matches!(result, Some(Err(Error::Bus(bits))) if bits & int::SRC_DEC_ERR != 0),
                    "fault status",
                )?;
                drop(t);
                check(retired(7), "fault stop proof")?;
                faults.record(watch.collect()?, 1 << 7, true, false);
                Ok(())
            })?;
            let mut src = dma(self.pool.lease(1, 4))?;
            scope(self.pcie, &mut || {
                let watch = observe::begin(1 << 7, 0, 0)?;
                src.as_mut_slice().fill(0x53);
                let t = dma(fault_channel.try_start(&mut src, &mut dst))?;
                Trial {
                    irq: &self.irq,
                    wait: &mut self.wait,
                    end: deadline(),
                    mode: Mode::Async,
                }
                .sram(t, 7)?;
                faults.record(watch.collect()?, 1 << 7, true, false);
                check(retired(7) && same(&dst, 0x53), "fault recovery result")
            })?;
        }
        drop(dst);
        self.row("cancel", 0, 0, 1, Mode::Async, cancels)?;
        self.row("fault", 7, 0, 4, Mode::Async, faults)?;
        Ok(())
    }
}
