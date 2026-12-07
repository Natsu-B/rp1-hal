use crate::rp1;
use rp1_hal::{
    clocks::Clocks,
    gpio::PadConfig,
    pio::{Irq, PioPin, Rx, WaitError},
    timer::{Deadline, Duration, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry};

#[cfg(not(feature = "motion-pwm"))]
mod digital;
#[cfg(feature = "motion-pwm")]
mod pwm;
// Included rather than linked from lab-support: the crate boundary changes the measured code.
#[path = "../../support/src/stack_watermark.rs"]
mod stack_watermark;

type Checked<T> = Result<T, &'static str>;
type FifoIrq = Irq<1, 3>;
type Input<const N: u8> = Rx<N, FifoIrq>;
const DOWN: PadConfig = PadConfig::INPUT_DEFAULT;

macro_rules! log {
    ($($arg:tt)*) => {
        super::write_log(format_args!($($arg)*)).unwrap()
    };
}
use log;

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let stack = unsafe { stack_watermark::paint_core::<0>() };
    let mut sys = rp1::platform::prepare(&mut core, p.platform)
        .and_then(|prepared| prepared.start())
        .unwrap();
    rp1_hal::log!(
        "PIO_E_BOOT clock={} stack0_free={}\n",
        sys.clocks.sys().raw(),
        stack.free_bytes()
    )
    .unwrap();
    p.proc1.launch(&mut core).unwrap();
    rp1::link::enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0, Duration::secs(10)).unwrap();
    loop {
        rp1_rt::wait_for_event();
    }
}

#[entry(proc1)]
fn main1(core: Proc1, p: rp1::Proc1Resources) -> ! {
    let stack = unsafe { stack_watermark::paint() };
    let clocks = Clocks::wait_from_proc0(&core, Duration::millis(10)).unwrap();
    #[cfg(not(feature = "motion-pwm"))]
    digital::run(p, &clocks, stack);
    #[cfg(feature = "motion-pwm")]
    pwm::run(p, &clocks, stack);
}

fn check(ok: bool, message: &'static str) -> Checked<()> {
    if ok { Ok(()) } else { Err(message) }
}

fn now() -> u32 {
    Timer::new().now_32().ticks()
}

fn deadline(us: u32) -> Deadline {
    Deadline::after(Duration::micros(us)).unwrap()
}

fn reg(address: usize) -> u32 {
    // Borrowed GPIO/PIO state is only read here.
    unsafe { (address as *const u32).read_volatile() }
}

/// Park the receiving pad first, before any source on its net is routed.
fn park_pin<const N: u8>(pin: PioPin<N>) -> PioPin<N> {
    park_pad(N);
    pin
}

fn park_pad(n: u8) {
    let i = usize::from(n);
    unsafe {
        (0x4001_7004 as *mut u32).write_volatile(1 << 19);
        ((0x400f_0004 + i * 4) as *mut u32).write_volatile(0xc6);
        (0x400e_3004 as *mut u32).write_volatile(1 << n);
        ((0x400d_0004 + i * 8) as *mut u32).write_volatile((2 << 14) | 5);
    }
}

fn pad_safe(n: usize) -> bool {
    reg(0x400f_0004 + n * 4) & 0xc0 == 0xc0 && reg(0x400d_0004 + n * 8) >> 14 & 3 == 2
}

fn dma_disabled() -> bool {
    (0..4).all(|sm| (reg(0xf000_00e4 + 0x20 * sm) | reg(0xf000_00e8 + 0x20 * sm)) >> 31 == 0)
}

fn rx<const N: u8>(input: &mut Input<N>, wait: &mut WaitTimer, end: Deadline) -> Checked<u32> {
    let word = input
        .blocking(wait)
        .read_until(end)
        .map_err(|error| match error {
            WaitError::Timeout => "rx_timeout",
            _ => "rx_wait",
        })?;
    check(!input.stalled(), "rx_bandwidth")?;
    Ok(word)
}

#[cfg(not(feature = "motion-pwm"))]
fn quiet<const N: u8>(input: &mut Input<N>, wait: &mut WaitTimer, us: u32) -> Checked<()> {
    let result = input.blocking(wait).read_until(deadline(us + 1));
    check(matches!(result, Err(WaitError::Timeout)), "extra_edge")?;
    check(!input.stalled(), "rx_bandwidth")
}

#[derive(Clone, Copy, Default)]
struct Stamp {
    lo: u32,
    hi: u32,
}

impl Stamp {
    fn span(self, end: Self) -> (u32, u32) {
        let lower = (end.lo.wrapping_sub(self.hi) as i32)
            .saturating_sub(1)
            .max(0) as u32;
        let upper = end.hi.wrapping_sub(self.lo).saturating_add(1);
        (lower, upper)
    }
}

fn anchored<const N: u8>(
    input: &mut Input<N>,
    wait: &mut WaitTimer,
    end: Deadline,
) -> Checked<(u32, Stamp)> {
    let lo = now();
    check(input.is_empty(), "anchor_backlog")?;
    let word = rx(input, wait, end)?;
    let hi = now();
    Ok((word, Stamp { lo, hi }))
}

fn report_window(
    run: u32,
    case: u32,
    i: usize,
    start: Stamp,
    end: Stamp,
    expected: u32,
) -> Checked<()> {
    let (lo, hi) = start.span(end);
    write_log(format_args!(
        "PIO_E_WINDOW run={run} case={case} i={i} a={} b={} c={} d={} lo={lo} hi={hi}\n",
        start.lo, start.hi, end.lo, end.hi,
    ))
    .unwrap();
    check(
        lo >= expected * 99 / 100 && hi <= expected * 101 / 100,
        "timer_window",
    )
}

fn write_log(args: core::fmt::Arguments<'_>) -> core::fmt::Result {
    struct Sink;
    impl core::fmt::Write for Sink {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            for byte in text.bytes() {
                let start = now();
                while reg(0x4003_0018) & (1 << 5) != 0 {
                    if now().wrapping_sub(start) >= 10_000 {
                        return Err(core::fmt::Error);
                    }
                }
                unsafe { (0x4003_0000 as *mut u32).write_volatile(u32::from(byte)) };
            }
            Ok(())
        }
    }
    core::fmt::write(&mut Sink, args)
}

fn pad_high(n: usize) -> bool {
    reg(0x400d_0000 + n * 8) & (1 << 17) != 0
}
