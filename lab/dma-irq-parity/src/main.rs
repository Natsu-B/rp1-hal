//! Counted completion delivery on one core with a read-only terminal observer on its peer.
#![no_std]
#![no_main]
#![cfg_attr(
    feature = "register-diagnostic",
    allow(dead_code, unreachable_code, unused_mut, unused_variables)
)]

mod observe;
mod score;
#[allow(dead_code)]
// Included rather than linked from lab-support: the crate boundary changes the measured code.
#[path = "../../support/src/stack_watermark.rs"]
mod stack_watermark;

use core::{
    future::Future,
    pin::{Pin, pin},
    task::{Context, Poll},
};
use rp1_hal::{
    Try,
    dma::{BusAddr, Error, Lease, PioFifo, PioTransfer, PioTx, Transfer},
    pac::dw_axi_dmac::{
        BASE, ch, common,
        int::{self, TERMINAL},
    },
    pio::{InstalledProgram, PIOBuilder, PIOExt, Rx, UninitStateMachine},
    scmi::Scmi,
    timer::{Deadline, Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

use observe::{Stimulus, observe_irq, read, tick, write};

#[cfg(any(feature = "diagnostic", feature = "register-diagnostic"))]
macro_rules! log {
    ($($arg:tt)*) => { write_log(format_args!($($arg)*)) };
}

#[cfg(feature = "register-diagnostic")]
mod register_diagnostic;

// The counted rows only need text and decimal words.
#[inline(never)]
fn write_text(text: &[u8]) -> Checked<()> {
    const UART0: usize = 0x4003_0000;
    for &byte in text {
        check(
            until(10_000, || read(UART0 + 0x18) & (1 << 5) == 0),
            "UART busy",
        )?;
        write(UART0, u32::from(byte));
    }
    Ok(())
}

#[inline(never)]
fn write_decimal(mut value: u32) -> Checked<()> {
    let mut digits = [0; 10];
    for i in (0..digits.len()).rev() {
        digits[i] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return write_text(&digits[i..]);
        }
    }
    unreachable!()
}

#[cfg(any(feature = "diagnostic", feature = "register-diagnostic"))]
fn write_log(args: core::fmt::Arguments<'_>) {
    struct Uart;
    impl core::fmt::Write for Uart {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            write_text(text.as_bytes()).map_err(|_| core::fmt::Error)
        }
    }
    let _ = core::fmt::write(&mut Uart, args);
}

rp1_rt::bind!();

include!("../../ping-word.rs");
type Checked<T> = Result<T, &'static str>;
type Dma<const N: u8> = rp1::DmaChannel<N>;
const OWNER: u8 = if cfg!(feature = "proc0") { 0 } else { 1 };
const NORMAL: u32 = if cfg!(feature = "diagnostic") {
    16
} else {
    1_000
};
const RECOVERY: u32 = if cfg!(feature = "diagnostic") { 5 } else { 100 };
/// The matrix is split over two images.
const RECOVERY_SUITE: bool = cfg!(feature = "recovery");
const WINDOW: u32 = 1_000;
const CAPACITY: usize = 1040;
const CANARY: u8 = 0xa5;
const CTRL: usize = 0xf000_0000;
const RX0_FIFO: u32 = 0x4017_8010;
const FDEBUG: usize = CTRL + 8;
const FLEVEL: usize = CTRL + 12;
const DENIED_BUS_ADDRESS: BusAddr = BusAddr(0xc0_6000_0000);

#[unsafe(link_section = ".shared")]
static mut FAULT_DESTINATION: [u32; 4] = [0; 4];

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    // SAFETY: entry on proc0, before anything enables its interrupts.
    let stack = unsafe { stack_watermark::paint_core::<0>() };
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .ok()
        .unwrap();
    p.proc1.launch(&mut core).ok().unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, Duration::secs(10))
        .ok()
        .unwrap();

    #[cfg(feature = "proc0")]
    campaign!(&sys.clocks, Some(&sys.scmi), p, stack);
    #[cfg(not(feature = "proc0"))]
    observe::peer(&stack)
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    // SAFETY: entry on proc1, before anything enables its interrupts.
    let stack = unsafe { stack_watermark::paint_core::<1>() };
    #[cfg(not(feature = "proc0"))]
    {
        let clocks = rp1_hal::clocks::Clocks::wait_from_proc0(&core, Duration::millis(10))
            .ok()
            .unwrap();
        campaign!(&clocks, None, p, stack);
    }
    #[cfg(feature = "proc0")]
    {
        let _ = (core, p);
        observe::peer(&stack)
    }
}

macro_rules! campaign {
    ($clocks:expr, $scmi:expr, $p:ident, $stack:ident) => {{
        let (pio, sms) = split_pio!($p, $clocks);
        let mut dma = $p.dma.init($clocks).ok().unwrap();
        let mut ping = $p.link.open().ok().unwrap().ping;
        let tx = rp1_hal::pio::pio_asm!(
            ".wrap_target",
            "header:",
            "pull block",
            "mov x, osr",
            "jmp !x header",
            "jmp x-- count",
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
            wait: $p.wait_timer,
            pool: $p.dma_pool,
            scmi: $scmi,
            run: 0,
            sequence: 0,
        };
        let mut tokens = (sms.sm0, sms.sm1, sms.sm2, sms.sm3);
        observe::start_cycles();
        let _ = log_ready($clocks.sys().raw());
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
            #[cfg(feature = "register-diagnostic")]
            {
                let (machine, rx_fifo, fifo) = PIOBuilder::from_installed_program(&tx)
                    .clock_divisor_fixed_point(4, 0)
                    .build(tokens.0)
                    .ok()
                    .unwrap();
                register_diagnostic::run(&mut rig.pool);
                let result = (|| {
                    let mut tx_fifo = fifo.into_dma(machine);
                    rig.late_and_fault(&mut dma.ch0, &mut dma.ch7)?;
                    rig.late_copy(&mut dma.ch0, 0)?;
                    rig.late_copy(&mut dma.ch7, 7)?;
                    rig.late_pio(
                        0,
                        tx.offset(),
                        true,
                        &mut TxTrial {
                            deep: &mut dma.ch0,
                            shallow: &mut dma.ch7,
                            tx: &mut tx_fifo,
                        },
                    )?;
                    rig.late_pio(
                        7,
                        tx.offset(),
                        true,
                        &mut TxTrial {
                            deep: &mut dma.ch0,
                            shallow: &mut dma.ch7,
                            tx: &mut tx_fifo,
                        },
                    )?;
                    rig.cancel_held_tx(&mut dma.ch0, &mut tx_fifo)?;
                    let (machine, fifo) = tx_fifo.try_into_inner().map_err(|_| "late TX held")?;
                    let (token, _) = machine.uninit(rx_fifo, fifo);
                    let (_machine, rx_fifo, _tx) = PIOBuilder::from_installed_program(&rx)
                        .clock_divisor_fixed_point(4, 0)
                        .build(token)
                        .map_err(|_| "late RX build")?;
                    let mut rx_fifo = rx_fifo.into_dma();
                    rig.late_pio(
                        0,
                        rx.offset(),
                        false,
                        &mut RxTrial {
                            deep: &mut dma.ch0,
                            shallow: &mut dma.ch7,
                            rx: &mut rx_fifo,
                        },
                    )?;
                    rig.late_pio(
                        7,
                        rx.offset(),
                        false,
                        &mut RxTrial {
                            deep: &mut dma.ch0,
                            shallow: &mut dma.ch7,
                            rx: &mut rx_fifo,
                        },
                    )
                })();
                log!(
                    "D_IRQ_HAL_DIAGNOSTIC core={OWNER} pass={} error={}\n",
                    u8::from(result.is_ok()),
                    result.err().unwrap_or("none")
                );
                park();
            }
            rig.run = run;
            rig.sequence = 0;
            let start = tick();
            let result = (|| {
                let (sm0, sm1, sm2, sm3) = tokens;
                if RECOVERY_SUITE {
                    let (sm0, sm1) = rig.pair(sm0, sm1, &rx, &mut dma.ch0, &mut dma.ch7)?;
                    return Ok::<_, &'static str>((sm0, sm1, sm2, sm3));
                }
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
                rig.copies(channels)?;
                let sm0 = rig.sm(sm0, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm1 = rig.sm(sm1, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm2 = rig.sm(sm2, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                let sm3 = rig.sm(sm3, &tx, &rx, &mut dma.ch0, &mut dma.ch7)?;
                Ok((sm0, sm1, sm2, sm3))
            })();
            let free = [
                ("owner_free", $stack.free_bytes() as u32),
                ("peer_free", observe::peer_stack_free()),
            ];
            log_fields("STACK", run, &free);
            let fields = [
                ("rows", rig.sequence),
                ("start", start),
                ("end", tick()),
                ("pass", u32::from(result.is_ok())),
            ];
            let _ = log_end(run, &fields, result.as_ref().err().copied());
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

fn log_heading(line: &str) -> Checked<()> {
    write_text(b"D_IRQ_")?;
    write_text(line.as_bytes())?;
    write_text(b" core=")?;
    write_decimal(u32::from(OWNER))
}

#[inline(never)]
fn log_columns(fields: &[(&str, u32)]) -> Checked<()> {
    for &(name, value) in fields {
        write_text(b" ")?;
        write_text(name.as_bytes())?;
        write_text(b"=")?;
        write_decimal(value)?;
    }
    Ok(())
}

#[inline(never)]
fn log_ready(hz: u32) -> Checked<()> {
    log_heading("READY")?;
    write_text(if RECOVERY_SUITE {
        b" suite=recovery hz="
    } else {
        b" suite=transfer hz="
    })?;
    write_decimal(hz)?;
    write_text(b" quantization_us=1\n")
}

#[inline(never)]
fn log_end(run: u32, fields: &[(&str, u32)], error: Option<&str>) -> Checked<()> {
    log_heading("END")?;
    log_columns(&[("run", run)])?;
    log_columns(fields)?;
    write_text(b" error=")?;
    write_text(error.unwrap_or("none").as_bytes())?;
    write_text(b"\n")
}

fn report_fields(line: &str, run: u32, fields: &[(&str, u32)]) -> Checked<()> {
    log_heading(line)?;
    log_columns(&[("run", run)])?;
    log_columns(fields)?;
    write_text(b"\n")
}

fn log_fields(line: &str, run: u32, fields: &[(&str, u32)]) {
    let _ = report_fields(line, run, fields);
}

#[inline(never)]
fn log_row(label: &str, mode: &str, fields: &[u32], hash: u32) -> Checked<()> {
    write_text(b"D_IRQ_ROW ")?;
    write_text(label.as_bytes())?;
    write_text(b" ")?;
    write_text(mode.as_bytes())?;
    for field in fields.iter().copied().chain([hash]) {
        write_text(b" ")?;
        write_decimal(field)?;
    }
    write_text(b"\n")
}

/// What one wait reports besides its result.
#[derive(Clone, Copy)]
struct Wait {
    /// The first poll left the await pending.
    pending: bool,
    /// Core cycles when the wait returned.
    returned: u32,
}

impl Wait {
    fn now(pending: bool) -> Self {
        Self {
            pending,
            returned: observe::cycles(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sram,
    Pio,
    Cancel,
    Fault,
}

/// Each delivery wakes the one registered task, including the PIO request ACK.
fn expected_wakes(mode: Mode, kind: Kind, acks: u32) -> core::ops::RangeInclusive<u32> {
    match (mode, kind) {
        (Mode::Blocking, _) => 0..=0,
        // The stop proof after a fault can arrive with the fault or as a second delivery.
        (Mode::Async, Kind::Fault) => 1..=2,
        // The stop can be proven before the await registers its waker.
        (Mode::Async, Kind::Cancel) => 0..=1 + acks,
        (Mode::Async, _) => 1 + acks..=1 + acks,
    }
}

trait CopyTrial {
    fn start<'t>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        dst: &'t mut Lease<'_>,
    ) -> Result<Transfer<'t, rp1::DmaMode>, Error>;
}

impl<const N: u8> CopyTrial for Dma<N> {
    fn start<'t>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        dst: &'t mut Lease<'_>,
    ) -> Result<Transfer<'t, rp1::DmaMode>, Error> {
        self.try_start(src, dst)
    }
}

/// One FIFO and the two channels that take turns on it.
trait PioTrial {
    fn start<'t>(
        &'t mut self,
        channel: u8,
        lease: &'t mut Lease<'_>,
    ) -> Result<PioTransfer<'t, rp1::DmaMode>, Error>;
}

struct TxTrial<'c, 'program, 'pio, const SM: u8, I> {
    deep: &'c mut Dma<0>,
    shallow: &'c mut Dma<7>,
    tx: &'c mut PioTx<'program, 'pio, SM, I>,
}

impl<const SM: u8, I> PioTrial for TxTrial<'_, '_, '_, SM, I> {
    fn start<'t>(
        &'t mut self,
        channel: u8,
        lease: &'t mut Lease<'_>,
    ) -> Result<PioTransfer<'t, rp1::DmaMode>, Error> {
        match channel {
            0 => self.deep.try_start_to_pio(lease, self.tx).map(Into::into),
            _ => self
                .shallow
                .try_start_to_pio(lease, self.tx)
                .map(Into::into),
        }
    }
}

struct RxTrial<'c, const SM: u8, I> {
    deep: &'c mut Dma<0>,
    shallow: &'c mut Dma<7>,
    rx: &'c mut PioFifo<Rx<SM, I>>,
}

impl<const SM: u8, I> PioTrial for RxTrial<'_, SM, I> {
    fn start<'t>(
        &'t mut self,
        channel: u8,
        lease: &'t mut Lease<'_>,
    ) -> Result<PioTransfer<'t, rp1::DmaMode>, Error> {
        match channel {
            0 => self.deep.try_start_from_pio(self.rx, lease),
            _ => self.shallow.try_start_from_pio(self.rx, lease),
        }
    }
}

struct Rig<'a> {
    wait: WaitTimer,
    pool: rp1_hal::dma::Pool<2>,
    scmi: Option<&'a Scmi<Proc0>>,
    run: u32,
    sequence: u32,
}

struct Trial<'a> {
    wait: &'a mut WaitTimer,
    end: Deadline,
    mode: Mode,
    stimulus: Stimulus,
}

struct Task<'a> {
    channel: u8,
    observed: u32,
    future: Option<Pin<&'a mut dyn Future<Output = Result<(), Error>>>>,
}

impl<'a> Task<'a> {
    fn new(channel: u8, future: Pin<&'a mut dyn Future<Output = Result<(), Error>>>) -> Self {
        Self {
            channel,
            // No waker reports this count, so the first pass polls the future.
            observed: u32::MAX,
            future: Some(future),
        }
    }
}

/// Polls each future once, starts the stimulus, then polls only after its channel's waker.
/// Also returns whether the first pass left something pending.
#[inline(never)]
fn poll_woken(
    wait: &mut WaitTimer,
    end: Deadline,
    tasks: &mut [Task<'_>],
    stimulus: Stimulus,
) -> (Result<(), Error>, Wait) {
    let mut poll = || {
        let mut pending = false;
        for task in &mut *tasks {
            let Some(future) = &mut task.future else {
                continue;
            };
            let wakes = observe::wakes(task.channel);
            if wakes != core::mem::replace(&mut task.observed, wakes) {
                let waker = observe::waker(task.channel);
                if let Poll::Ready(result) = future.as_mut().poll(&mut Context::from_waker(&waker))
                {
                    task.future = None;
                    if result.is_err() {
                        return Some(result);
                    }
                    continue;
                }
            }
            pending = true;
        }
        (!pending).then_some(Ok(()))
    };
    let first = poll();
    stimulus.handoff();
    let waited = first.is_none();
    let result = first
        .map_or_else(|| wait.wait_until(end, poll), Ok)
        .unwrap_or_else(|error| Err(error.into()));
    (result, Wait::now(waited))
}

fn async_wait(
    wait: &mut WaitTimer,
    end: Deadline,
    channel: u8,
    future: impl Future<Output = Result<(), Error>>,
    stimulus: Stimulus,
) -> (Result<(), Error>, Wait) {
    poll_woken(wait, end, &mut [Task::new(channel, pin!(future))], stimulus)
}

fn blocking(result: Result<(), Error>) -> (Result<(), Error>, Wait) {
    (result, Wait::now(false))
}

impl<'a> Trial<'a> {
    #[inline(never)]
    fn new(wait: &'a mut WaitTimer, mode: Mode, stimulus: Stimulus) -> Self {
        Self {
            wait,
            end: deadline(),
            mode,
            stimulus,
        }
    }

    #[inline(never)]
    fn sram(&mut self, mut t: Transfer<'_, rp1::DmaMode>, channel: u8) -> Checked<Wait> {
        let (result, waited) = match self.mode {
            Mode::Blocking => {
                self.stimulus.handoff();
                blocking(t.blocking(self.wait).wait_until(self.end))
            }
            Mode::Async => async_wait(self.wait, self.end, channel, t.completed(), self.stimulus),
        };
        dma(result)?;
        returned(self.end, channel, None)?;
        check(
            t.try_reclaim().is_ok_and(|result| result.is_ok()),
            "copy retire",
        )?;
        Ok(waited)
    }

    #[inline(never)]
    fn pio(
        &mut self,
        mut t: PioTransfer<'_, rp1::DmaMode>,
        channel: u8,
        dreq: usize,
        expected: Result<(), Error>,
        require_ack: bool,
    ) -> Checked<Wait> {
        let (result, waited) = match self.mode {
            Mode::Blocking => {
                self.stimulus.handoff();
                blocking(t.blocking(self.wait).wait_until(self.end))
            }
            Mode::Async => async_wait(self.wait, self.end, channel, t.completed(), self.stimulus),
        };
        if result != expected {
            return dma(result).and(Err("PIO result"));
        }
        if require_ack {
            check(
                observe::acks(channel) == 1,
                "PIO ACK missing at wait return",
            )?;
        }
        returned(self.end, channel, Some(dreq))?;
        check(
            t.try_reclaim().is_ok_and(|result| result == expected),
            "PIO retire",
        )?;
        Ok(waited)
    }
}

#[cfg(feature = "register-diagnostic")]
fn check_latched(channel: u8) -> Checked<()> {
    check(
        until(500, || observe::notices(channel) == 1),
        "late terminal",
    )?;
    check(
        observe::entries() == 1 && read(0xe000_e204) & (1 << 8) == 0,
        "late terminal repend",
    )
}

#[cfg(feature = "register-diagnostic")]
fn check_late_result(
    capture: &observe::Capture,
    channel: u8,
    pio: bool,
    mode: Mode,
) -> Checked<()> {
    let i = usize::from(channel);
    let [lo, hi, arrival] = [capture.before[i], capture.after[i], capture.arrival[i]];
    if hi == 0 || hi.wrapping_sub(lo) >= 50 || arrival.wrapping_sub(lo) >= 50 {
        log!("D_IRQ_LATE_BAD_BRACKET core={OWNER} ch={channel} lo={lo} hi={hi} isr={arrival}\n");
        return Err("late terminal bracket");
    }
    check(
        capture.notices[i] == 1
            && capture.notices.iter().sum::<u32>() == 1
            && capture.acks[i] == u32::from(pio)
            && capture.other == 0
            && observe::wakes(channel) <= u32::from(mode == Mode::Async) * capture.acks[i],
        "late delivery proof",
    )
}

#[cfg(feature = "register-diagnostic")]
fn log_late(target: &str, mode: Mode, ch: u8, words: usize, capture: &observe::Capture) {
    let mode = if mode == Mode::Blocking {
        "wfe"
    } else {
        "async"
    };
    let i = usize::from(ch);
    let [lo, hi, arrival] = [capture.before[i], capture.after[i], capture.arrival[i]];
    log!(
        "D_IRQ_LATE core={OWNER} target={target} mode={mode} ch={ch} words={words} lo={lo} hi={hi} isr={arrival}\n"
    );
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
        Error::Quarantined(_) => "DMA quarantined",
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

fn reconfigure_fifo(sm: u8, entry: u8) {
    let shift = CTRL + 0xd4 + 0x20 * usize::from(sm);
    let original = read(shift);
    write(shift, original ^ (1 << 31));
    write(shift, original);
    // SM_RESTART clears ISR state while preserving the program counter.
    write(CTRL + 0xdc + 0x20 * usize::from(sm), u32::from(entry));
}

// Share single-SM setup to stay within the recovery image budget.
#[inline(never)]
fn reset_fifo(sm: u8, entry: u8) {
    reset_sm(sm);
    reconfigure_fifo(sm, entry);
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
    false
}

fn dreq(sm: u8, tx: bool) -> usize {
    CTRL + if tx { 0xe4 } else { 0xe8 } + 0x20 * usize::from(sm)
}

/// Samples what a wait left behind before reclaim or Drop can advance it. Only the thread's
/// acknowledge masks the signal, so a Ready ahead of the stop proof cannot pass.
#[inline(never)]
fn returned(end: Deadline, channel: u8, dreq: Option<usize>) -> Checked<()> {
    let retired = retired(channel) && dreq.is_none_or(|control| read(control) >> 31 == 0);
    check(retired, "early ready")?;
    check(Timer::new().now() < end.instant(), "deadline probe")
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
fn scope(scmi: Option<&Scmi<Proc0>>, f: &mut dyn FnMut() -> Checked<()>) -> Checked<()> {
    let start = tick();
    let result = if let Some(scmi) = scmi {
        scmi.deferred(f).map_err(|_| "SCMI scope")?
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
    waits: u32,
    wakes: u32,
    internal_ack: u32,
    paired: u32,
    bad: u32,
    max_us: u32,
    worst: [u32; 3],
    min_timeout: u32,
    max_timeout: u32,
    /// Cycles from the entry of the first IRQ40 to the return of the wait.
    retire_max: u32,
}

impl Counts {
    fn new() -> Self {
        Self {
            start: tick(),
            ..Self::default()
        }
    }

    #[inline(never)]
    fn record(&mut self, capture: observe::Capture, mask: u8, mode: Mode, kind: Kind, wait: Wait) {
        self.executed += 1;
        self.waits += u32::from(wait.pending);
        self.pending += u32::from(capture.pending != 0);
        self.opposite += capture.other;
        self.paired += u32::from(capture.paired == u32::from(mask) && mask.count_ones() == 2);

        for n in 0..8 {
            let i = usize::from(n);
            let notices = capture.notices[i];
            let wakes = observe::wakes(n);
            self.wakes += wakes;
            if mask == 1 << n {
                let retire = observe::cycles_between(capture.entry[i], wait.returned);
                self.retire_max = self.retire_max.max(retire);
            }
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
                    || capture.acks[i] > u32::from(matches!(kind, Kind::Pio | Kind::Cancel))
                    || !expected_wakes(mode, kind, capture.acks[i]).contains(&wakes),
            );
            if max >= self.max_us {
                self.max_us = max;
                self.worst = [lo, hi, arrival];
            }
        }
    }
}

struct AckBench<'a, 't> {
    t: &'a mut PioTransfer<'t, rp1::DmaMode>,
}

impl score::Bench for AckBench<'_, '_> {
    fn channel(&self) -> score::Registers {
        observe::registers()
    }
    fn deliveries(&self) -> u32 {
        observe::deliveries(0)
    }
    fn cycles(&self) -> u32 {
        observe::cycles()
    }
    fn request(&mut self, on: bool) {
        write(CTRL, if on { 1 | 1 << 8 } else { 0 });
    }
    fn step(&mut self) {
        // The wait after the trial reports an error of this step.
        let _ = self.t.try_complete();
    }
    fn until(&self, ready: impl Fn(&Self) -> bool) -> bool {
        until(WINDOW, || ready(self))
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
            c.waits,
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
            c.retire_max,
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
        let _ = log_row(label, mode, &fields, hash);
        Ok(())
    }

    #[cfg(feature = "register-diagnostic")]
    fn late_and_fault(&mut self, normal: &mut Dma<0>, fault: &mut Dma<7>) -> Checked<()> {
        let [mut src, mut dst] = dma(self.pool.leases(1028))?;
        src.as_mut_slice().fill(0x4c);
        let observation = observe::begin(1, 0, 0)?;
        let mut late = dma(normal.try_start(&mut src, &mut dst))?;
        check(
            until(200, || observe::notices(0) == 1),
            "late copy delivery",
        )?;
        let _ = until(1_000, || false);
        let entries = observe::entries();
        let capture = observation.collect()?;
        check(entries == 1 && capture.notices[0] == 1, "late copy repend")?;
        let start = tick();
        dma(late.blocking(&mut self.wait).wait_until(deadline()))?;
        let waited = tick().wrapping_sub(start);
        check(
            late.try_reclaim().is_ok_and(|r| r.is_ok()),
            "late copy retire",
        )?;
        check(same(&dst, 0x4c), "late copy data")?;
        log!("D_IRQ_LATCHED core={OWNER} entries={entries} wait_us={waited}\n");

        let observation = observe::begin(0x81, 0, 0)?;
        let fault_dst = dma(BusAddr::from_proc((&raw mut FAULT_DESTINATION) as usize))?;
        let mut raw = dma(unsafe { fault.start_raw(DENIED_BUS_ADDRESS, fault_dst, 16) })?;
        check(
            until(200, || observe::notices(7) == 1),
            "concurrent fault delivery",
        )?;
        let fault_live = read(BASE + common::CHEN) & 0x80;
        let fault_entry = observe::fault_chen() & 0x80;
        let mut good = dma(normal.try_start(&mut src, &mut dst))?;
        dma(good.blocking(&mut self.wait).wait_until(deadline()))?;
        check(
            good.try_reclaim().is_ok_and(|r| r.is_ok()),
            "concurrent copy retire",
        )?;
        let mut result = Ok(Try::WouldBlock);
        check(
            until(500, || {
                result = raw.try_complete();
                result != Ok(Try::WouldBlock)
            }),
            "concurrent fault retire",
        )?;
        check(
            matches!(result, Err(Error::Bus(bits)) if bits & int::SRC_DEC_ERR != 0),
            "concurrent fault status",
        )?;
        drop(raw);
        let capture = observation.collect()?;
        check(
            capture.notices[0] == 1 && capture.notices[7] == 1,
            "concurrent delivery counts",
        )?;
        log!(
            "D_IRQ_FAULT_PAIR core={OWNER} active_at_entry={} active_before_retire={} fault=1 other=1\n",
            u8::from(fault_entry != 0),
            u8::from(fault_live != 0)
        );
        Ok(())
    }

    #[cfg(feature = "register-diagnostic")]
    fn late_copy(&mut self, bench: &mut dyn CopyTrial, channel: u8) -> Checked<()> {
        let [mut src, mut dst] = dma(self.pool.leases(CAPACITY))?;
        for len in [1, 257] {
            set_len(&mut src, len)?;
            set_len(&mut dst, len)?;
            src.as_mut_slice().fill(0x56);
            for mode in [Mode::Blocking, Mode::Async] {
                dst.as_mut_slice().fill(CANARY);
                let watch = observe::begin(1 << channel, 0, 0)?;
                watch.hold_irq();
                let transfer = dma(bench.start(&mut src, &mut dst))?;
                Stimulus::IrqAfterTerminal.handoff();
                check_latched(channel)?;
                Trial::new(&mut self.wait, mode, Stimulus::None).sram(transfer, channel)?;
                let capture = watch.collect()?;
                check_late_result(&capture, channel, false, mode)?;
                check(same(&dst, 0x56) && retired(channel), "late SRAM proof")?;
                log_late("sram", mode, channel, len, &capture);
            }
        }
        Ok(())
    }

    #[cfg(feature = "register-diagnostic")]
    fn late_pio(
        &mut self,
        channel: u8,
        entry: u8,
        tx: bool,
        bench: &mut dyn PioTrial,
    ) -> Checked<()> {
        let mut lease = dma(self.pool.lease(0, CAPACITY))?;
        for len in [1, 257] {
            for mode in [Mode::Blocking, Mode::Async] {
                dma(lease.set_len(CAPACITY))?;
                lease.as_mut_slice().fill(CANARY);
                set_len(&mut lease, len)?;
                reset_fifo(0, entry);
                if tx {
                    for word in lease.as_mut_slice().chunks_exact_mut(4) {
                        word.copy_from_slice(&1u32.to_le_bytes());
                    }
                    lease.as_mut_slice()[..4].copy_from_slice(&(len as u32).to_le_bytes());
                }
                let watch = observe::begin(1 << channel, 1, 10)?;
                watch.hold_irq();
                let transfer = dma(bench.start(channel, &mut lease))?;
                Stimulus::IrqAfterTerminal.handoff();
                check_latched(channel)?;
                Trial::new(&mut self.wait, mode, Stimulus::None).pio(
                    transfer,
                    channel,
                    dreq(0, tx),
                    Ok(()),
                    false,
                )?;
                if tx {
                    check(until(500, || read_marker(0) == Some(9)), "late TX data")?;
                } else {
                    check(
                        lease.as_slice().chunks_exact(4).all(|w| w == [1, 0, 0, 0]),
                        "late RX data",
                    )?;
                }
                let capture = watch.collect()?;
                check_late_result(&capture, channel, true, mode)?;
                check(
                    retired(channel) && read(FDEBUG) & 0x0001_0100 == 0,
                    "late PIO proof",
                )?;
                tail_guard(&mut lease, len)?;
                log_late(if tx { "tx" } else { "rx" }, mode, channel, len, &capture);
            }
        }
        Ok(())
    }

    #[cfg(feature = "register-diagnostic")]
    fn cancel_held_tx<I>(
        &mut self,
        channel: &mut Dma<0>,
        tx: &mut PioTx<'_, '_, 0, I>,
    ) -> Checked<()> {
        let mut source = dma(self.pool.lease(0, 1028))?;
        source.as_mut_slice().fill(0x31);
        reset_sm(0);
        let observation = observe::begin(1, 0, 0)?;
        let mut transfer = dma(channel.try_start_to_pio(&mut source, tx))?;
        check(read(BASE + common::CHEN) & 1 == 1, "held TX active")?;
        let cancelled = transfer.blocking(&mut self.wait).cancel_until(deadline());
        let terminal = transfer.terminal_status();
        if cancelled.is_ok() {
            check(
                transfer
                    .try_reclaim()
                    .is_ok_and(|r| r == Err(Error::Cancelled)),
                "TX cancel reclaim",
            )?;
        } else {
            drop(transfer);
        }
        let capture = observation.collect()?;
        log!(
            "D_IRQ_TX_CANCEL core={OWNER} retired={} held={} status={terminal:08x} notify={} ack={}\n",
            u8::from(cancelled.is_ok()),
            u8::from(tx.is_quarantined()),
            capture.notices[0],
            capture.acks[0]
        );
        check(
            cancelled.is_ok()
                && terminal & int::CH_DISABLED != 0
                && capture.notices[0] == 1
                && retired(0),
            "TX cancel IRQ proof",
        )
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
                        scope(self.scmi, &mut || {
                            let capture = observe::begin(1 << n, 0, 10)?;
                            capture.hold_irq();
                            let transfer = channel.start(&mut src, &mut dst);
                            let t = dma(transfer)?;
                            let waited =
                                Trial::new(&mut self.wait, mode, Stimulus::Irq).sram(t, n as u8)?;
                            counts.record(capture.collect()?, 1 << n, mode, Kind::Sram, waited);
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
        let bench = &mut TxTrial {
            deep: &mut *deep,
            shallow: &mut *shallow,
            tx: &mut tx,
        };
        self.pio_rows(true, SM, tx_program.offset(), bench)?;
        let (machine, tx) = tx.try_into_inner().map_err(|_| "TX held")?;
        let (token, _) = machine.uninit(rx, tx);
        let (machine, rx, tx) = PIOBuilder::from_installed_program(rx_program)
            .clock_divisor_fixed_point(4, 0)
            .build(token)
            .map_err(|_| "RX SM build")?;
        let mut rx = rx.into_dma();
        let bench = &mut RxTrial {
            deep,
            shallow,
            rx: &mut rx,
        };
        self.pio_rows(false, SM, rx_program.offset(), bench)?;
        let rx = rx.try_into_inner().map_err(|_| "RX held")?;
        Ok(machine.uninit(rx, tx).0)
    }

    #[inline(never)]
    fn pio_rows(&mut self, tx: bool, sm: u8, entry: u8, bench: &mut dyn PioTrial) -> Checked<()> {
        for mode in [Mode::Blocking, Mode::Async] {
            for len in [1, 257] {
                for channel in [0, 7] {
                    self.pio_row(tx, channel, sm, entry, len, mode, bench)?;
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn pio_row(
        &mut self,
        tx: bool,
        channel: u8,
        sm: u8,
        entry: u8,
        len: usize,
        mode: Mode,
        bench: &mut dyn PioTrial,
    ) -> Checked<()> {
        let mut counts = Counts::new();
        let mut lease = dma(self.pool.lease(0, CAPACITY))?;
        for _ in 0..NORMAL {
            dma(lease.set_len(CAPACITY))?;
            lease.as_mut_slice().fill(CANARY);
            set_len(&mut lease, len)?;
            if tx {
                for word in lease.as_mut_slice().chunks_exact_mut(4) {
                    word.copy_from_slice(&1u32.to_le_bytes());
                }
                lease.as_mut_slice()[..4].copy_from_slice(&(len as u32).to_le_bytes());
            }
            scope(self.scmi, &mut || {
                reset_fifo(sm, entry);
                if tx && len == 1 {
                    // Hold DREQ until the SM pulls a padding word.
                    let fifo = CTRL + 0x14 + 4 * usize::from(sm);
                    for _ in 0..8 {
                        write(fifo, 0);
                    }
                }
                let watch = observe::begin(1 << channel, 1 << sm, 10)?;
                let transfer = dma(bench.start(channel, &mut lease))?;
                let waited = Trial::new(&mut self.wait, mode, Stimulus::Pio).pio(
                    transfer,
                    channel,
                    dreq(sm, tx),
                    Ok(()),
                    true,
                )?;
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
                counts.record(watch.collect()?, 1 << channel, mode, Kind::Pio, waited);
                check(
                    retired(channel) && read(FDEBUG) & (0x0001_0100 << sm) == 0,
                    "PIO proof",
                )
            })?;
            if !tx
                && let Some((word, bytes)) = lease
                    .as_slice()
                    .chunks_exact(4)
                    .enumerate()
                    .find(|(_, bytes)| *bytes != [1, 0, 0, 0])
            {
                #[cfg(feature = "diagnostic")]
                log!(
                    "D_IRQ_BAD_RX core={OWNER} ch={channel} sm={sm} word={word} got={:08x} pc={:02x}\n",
                    u32::from_le_bytes(bytes.try_into().unwrap()),
                    read(CTRL + 0xd8 + 0x20 * usize::from(sm))
                );
                let _ = (word, bytes);
                return Err("RX data");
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
        for mode in [Mode::Blocking, Mode::Async] {
            let mut counts = Counts::new();
            let [mut dst0, mut dst1] = dma(self.pool.leases(4))?;
            for _ in 0..NORMAL {
                scope(self.scmi, &mut || {
                    reset_sm(0);
                    reset_sm(1);
                    reconfigure_fifo(0, program.offset());
                    reconfigure_fifo(1, program.offset());
                    let capture = observe::begin(0x81, 3, 10)?;
                    let mut t0 = dma(a.try_start_from_pio(&mut rx0, &mut dst0))?;
                    let mut t1 = dma(b.try_start_from_pio(&mut rx1, &mut dst1))?;
                    let end = deadline();
                    let waited = if mode == Mode::Async {
                        let (f0, f1) = (pin!(t0.completed()), pin!(t1.completed()));
                        let tasks = &mut [Task::new(0, f0), Task::new(7, f1)];
                        let (result, waited) =
                            poll_woken(&mut self.wait, end, tasks, Stimulus::Pio);
                        dma(result)?;
                        waited
                    } else {
                        Stimulus::Pio.handoff();
                        dma(t0.blocking(&mut self.wait).wait_until(end))?;
                        dma(t1.blocking(&mut self.wait).wait_until(end))?;
                        Wait::now(false)
                    };
                    returned(end, 0, Some(dreq(0, false)))?;
                    returned(end, 7, Some(dreq(1, false)))?;
                    check(t0.try_reclaim().is_ok_and(|r| r.is_ok()), "pair retire 0")?;
                    check(t1.try_reclaim().is_ok_and(|r| r.is_ok()), "pair retire 7")?;
                    counts.record(capture.collect()?, 0x81, mode, Kind::Pio, waited);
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
            self.row("pair", 0, 0, 1, mode, counts)?;
        }
        self.recovery(&mut rx0, a, b, program.offset())?;
        self.ack_time(&mut rx0, a, program.offset())?;
        let mut tx0 = tx0.into_dma(sm0);
        for mode in [Mode::Blocking, Mode::Async] {
            self.cancel_tx(&mut tx0, a, mode)?;
        }
        let (sm0, tx0) = tx0.try_into_inner().map_err(|_| "cancel TX held")?;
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
        entry: u8,
    ) -> Checked<()> {
        for mode in [Mode::Blocking, Mode::Async] {
            let mut counts = Counts {
                min_timeout: u32::MAX,
                ..Counts::new()
            };
            let mut dst = dma(self.pool.lease(0, 4))?;
            for _ in 0..RECOVERY {
                scope(self.scmi, &mut || {
                    reset_fifo(0, entry);
                    let watch = observe::begin(1, 0, 0)?;
                    let mut t = dma(rx_channel.try_start_from_pio(rx, &mut dst))?;
                    let start = Timer::new().now();
                    let end =
                        Deadline::at(rp1_hal::timer::Instant::from_ticks(start.ticks() + 1_000));
                    let result = if mode == Mode::Async {
                        let future = t.completed();
                        async_wait(&mut self.wait, end, 0, future, Stimulus::None).0
                    } else {
                        t.blocking(&mut self.wait).wait_until(end)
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
                            && terminal_signal(0) == TERMINAL,
                        "timeout",
                    )?;
                    let watch = observe::begin(1, 1, 10)?;
                    let waited = Trial::new(&mut self.wait, mode, Stimulus::Pio).pio(
                        t,
                        0,
                        dreq(0, false),
                        Ok(()),
                        false,
                    )?;
                    counts.record(watch.collect()?, 1, mode, Kind::Pio, waited);
                    check(retired(0) && dst.as_slice() == [1, 0, 0, 0], "re-arm proof")
                })?;
            }
            drop(dst);
            self.row("timeout", 0, 0, 1, mode, counts)?;
            self.cancel(rx, rx_channel, entry, mode)?;
            self.stop(rx, rx_channel, entry, mode)?;
            self.fault(fault_channel, mode)?;
        }
        Ok(())
    }

    /// Times one retirement step and its request ACK, from before the step to IRQ40's read of
    /// the stopped ACK. A trial counts only if the channel held the payload block before the
    /// step, and the handler found the ACK block stopped with its DONE still latched.
    #[inline(never)]
    fn ack_time<I>(
        &mut self,
        rx: &mut PioFifo<Rx<0, I>>,
        channel: &mut Dma<0>,
        entry: u8,
    ) -> Checked<()> {
        let (mut max, mut executed, mut acks) = (0, 0, 0);
        let mut dst = dma(self.pool.lease(0, 4))?;
        let ack = dma(BusAddr::from_proc(dst.as_slice().as_ptr().addr()))?.0 as u32;
        for _ in 0..RECOVERY {
            scope(self.scmi, &mut || {
                reset_fifo(0, entry);
                let before = observe::deliveries(0);
                let mut t = dma(channel.try_start_from_pio(rx, &mut dst))?;
                let mut bench = AckBench { t: &mut t };
                let timed = score::time_ack(&mut bench, &observe::ACK, before, [RX0_FIFO, ack])?;
                if let Some((start, stopped)) = timed {
                    acks += 1;
                    max = max.max(observe::cycles_between(start, stopped));
                }
                dma(t.blocking(&mut self.wait).wait_until(deadline()))?;
                let reclaimed = t.try_reclaim().is_ok_and(|result| result.is_ok());
                check(
                    reclaimed && retired(0) && dst.as_slice() == [1, 0, 0, 0],
                    "ack proof",
                )?;
                executed += 1;
                Ok(())
            })?;
        }
        let fields = [("n", executed), ("acks", acks), ("max", max)];
        log_fields("TIME", self.run, &fields);
        Ok(())
    }

    #[inline(never)]
    fn cancel<I>(
        &mut self,
        rx: &mut PioFifo<Rx<0, I>>,
        channel: &mut Dma<0>,
        entry: u8,
        mode: Mode,
    ) -> Checked<()> {
        let (mut body, mut reuse) = (Counts::new(), Counts::new());
        let mut dst = dma(self.pool.lease(0, 4))?;
        for _ in 0..RECOVERY {
            scope(self.scmi, &mut || {
                reset_fifo(0, entry);
                let watch = observe::begin(1, 0, 0)?;
                dst.as_mut_slice().fill(CANARY);
                let mut t = dma(channel.try_start_from_pio(rx, &mut dst))?;
                // The cancel's own recheck alarm is later than this limit.
                let end = dma(Deadline::after(Duration::micros(WINDOW / 2)).map_err(Error::from))?;
                let mut stopped = match mode {
                    Mode::Blocking => t.blocking(&mut self.wait).cancel_until(deadline()),
                    Mode::Async => t.try_cancel(),
                };
                let mut waited = Wait::now(false);
                if mode == Mode::Async && stopped == Err(Error::Recovering) {
                    // One request, then only IRQ40 may report the stop and the ACK.
                    let future = t.completed();
                    (stopped, waited) = async_wait(&mut self.wait, end, 0, future, Stimulus::None);
                    check(stopped == Err(Error::Cancelled), "cancel await")?;
                } else {
                    check(stopped.is_ok(), "cancel stop")?;
                }
                returned(end, 0, Some(dreq(0, false)))?;
                check(
                    t.try_reclaim().is_ok_and(|r| r == Err(Error::Cancelled)),
                    "cancel proof",
                )?;
                body.record(watch.collect()?, 1, mode, Kind::Cancel, waited);
                check(retired(0) && same(&dst, CANARY), "late write")?;

                let watch = observe::begin(1, 1, 10)?;
                let t = dma(channel.try_start_from_pio(rx, &mut dst))?;
                let waited = Trial::new(&mut self.wait, mode, Stimulus::Pio).pio(
                    t,
                    0,
                    dreq(0, false),
                    Ok(()),
                    false,
                )?;
                reuse.record(watch.collect()?, 1, mode, Kind::Pio, waited);
                check(retired(0) && dst.as_slice() == [1, 0, 0, 0], "reuse result")
            })?;
        }
        drop(dst);
        self.row("cancel", 0, 0, 1, mode, body)?;
        self.row("cancel-reuse", 0, 0, 1, mode, reuse)
    }

    /// A full TX FIFO needs several drain steps, so `try_cancel` returns before the stop and the
    /// wait between two steps can see it. Each wait is short: only the next step drains.
    #[inline(never)]
    fn cancel_tx<I>(
        &mut self,
        tx: &mut PioTx<'_, '_, 0, I>,
        channel: &mut Dma<0>,
        mode: Mode,
    ) -> Checked<()> {
        let mut counts = Counts::new();
        let mut ends = score::Ends::default();
        let mut src = dma(self.pool.lease(0, CAPACITY))?;
        set_len(&mut src, 257)?;
        for _ in 0..RECOVERY {
            scope(self.scmi, &mut || {
                reset_sm(0);
                let watch = observe::begin(1, 0, 0)?;
                let mut t = dma(channel.try_start_to_pio(&mut src, tx))?;
                check(until(200, || t.tx_fifo_level() == 8), "TX fill")?;
                let limit = deadline();
                let waited = loop {
                    match t.try_cancel() {
                        Ok(()) => {
                            ends.drain += 1;
                            break Wait::now(false);
                        }
                        Err(Error::Recovering) => {}
                        Err(error) => return dma(Err(error)),
                    }
                    check(Timer::new().now() < limit.instant(), "TX stop")?;
                    let end = dma(Deadline::after(Duration::micros(40)).map_err(Error::from))?;
                    let pending = t.try_complete() == Ok(Try::WouldBlock);
                    let before = observe::deliveries(0);
                    let (result, mut waited) = if mode == Mode::Async {
                        let future = t.completed();
                        async_wait(&mut self.wait, end, 0, future, Stimulus::None)
                    } else {
                        let result = t.blocking(&mut self.wait).wait_until(end);
                        (result, Wait::now(true))
                    };
                    let returned = Timer::new().now();
                    match result {
                        Err(Error::Cancelled) => {
                            waited.pending = ends.wait(
                                returned.ticks(),
                                end.instant().ticks(),
                                pending && waited.pending,
                                observe::deliveries(0) != before,
                            );
                            break waited;
                        }
                        Err(Error::Timeout | Error::Recovering) => {}
                        _ => return Err("TX outcome"),
                    }
                };
                returned(limit, 0, Some(dreq(0, true)))?;
                check(
                    t.try_reclaim().is_ok_and(|r| r == Err(Error::Cancelled)),
                    "cancel proof",
                )?;
                counts.record(watch.collect()?, 1, mode, Kind::Cancel, waited);
                check(retired(0), "late status")
            })?;
        }
        drop(src);
        let fields = [
            ("async", u32::from(mode == Mode::Async)),
            ("drain", ends.drain),
            ("now", ends.now),
            ("irq", ends.irq),
            ("expired", ends.expired),
        ];
        log_fields("WAIT", self.run, &fields);
        self.row("cancel-tx", 0, 0, 257, mode, counts)
    }

    /// The peer disables the waiting channel, so the stop proof must arrive by IRQ40.
    #[inline(never)]
    fn stop<I>(
        &mut self,
        rx: &mut PioFifo<Rx<0, I>>,
        channel: &mut Dma<0>,
        entry: u8,
        mode: Mode,
    ) -> Checked<()> {
        let mut counts = Counts::new();
        let mut dst = dma(self.pool.lease(0, 4))?;
        for _ in 0..RECOVERY {
            scope(self.scmi, &mut || {
                reset_fifo(0, entry);
                let watch = observe::begin(1, 0, 10)?;
                dst.as_mut_slice().fill(CANARY);
                let t = dma(channel.try_start_from_pio(rx, &mut dst))?;
                let waited = Trial::new(&mut self.wait, mode, Stimulus::Stop).pio(
                    t,
                    0,
                    dreq(0, false),
                    Err(Error::Cancelled),
                    false,
                )?;
                counts.record(watch.collect()?, 1, mode, Kind::Pio, waited);
                check(retired(0) && same(&dst, CANARY), "late write")
            })?;
        }
        drop(dst);
        self.row("stop", 0, 0, 1, mode, counts)
    }

    #[inline(never)]
    fn fault(&mut self, channel: &mut Dma<7>, mode: Mode) -> Checked<()> {
        let (mut body, mut reuse) = (Counts::new(), Counts::new());
        let [mut src, mut dst] = dma(self.pool.leases(4))?;
        let fault_dst = dma(BusAddr::from_proc((&raw mut FAULT_DESTINATION) as usize))?;
        for _ in 0..RECOVERY {
            scope(self.scmi, &mut || {
                let watch = observe::begin(1 << 7, 0, 10)?;
                watch.hold_irq();
                // This is the same unmapped read stimulus as dma-parity.
                let fault = unsafe { channel.start_raw(DENIED_BUS_ADDRESS, fault_dst, 16) };
                let mut t = dma(fault)?;
                let end = deadline();
                let (result, waited) = if mode == Mode::Async {
                    let future = t.completed();
                    async_wait(&mut self.wait, end, 7, future, Stimulus::Irq)
                } else {
                    Stimulus::Irq.handoff();
                    blocking(t.blocking(&mut self.wait).wait_until(end))
                };
                check(
                    matches!(result, Err(Error::Bus(bits)) if bits & int::SRC_DEC_ERR != 0),
                    "fault status",
                )?;
                returned(end, 7, None)?;
                drop(t);
                body.record(watch.collect()?, 1 << 7, mode, Kind::Fault, waited);
                check(retired(7), "late status")
            })?;
            scope(self.scmi, &mut || {
                let watch = observe::begin(1 << 7, 0, 10)?;
                src.as_mut_slice().fill(0x53);
                watch.hold_irq();
                let t = dma(channel.try_start(&mut src, &mut dst))?;
                let waited = Trial::new(&mut self.wait, mode, Stimulus::Irq).sram(t, 7)?;
                reuse.record(watch.collect()?, 1 << 7, mode, Kind::Sram, waited);
                check(retired(7) && same(&dst, 0x53), "reuse result")
            })?;
        }
        drop((src, dst));
        self.row("fault", 7, 0, 4, mode, body)?;
        self.row("fault-reuse", 7, 0, 1, mode, reuse)
    }
}
