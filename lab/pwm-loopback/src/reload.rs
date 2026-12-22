use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::{
    clocks::Clocks,
    fugit::{ExtU32, RateExtU32},
    log,
    pwm::{Channel, Config, Irq, Running, Token, WaitError},
    timer::{Deadline, Timer, WaitTimer},
};
use rp1_rt::{Proc0, Proc1, entry, shared};

rp1_rt::bind!();

const TRIGGER: *mut u32 = (rp1_proto::LINK_START + rp1_proto::lab::slot(0x28) as u32) as *mut u32;
const SAMPLES: u32 = 1_000;
const TIMEOUTS: u32 = 100;

#[repr(transparent)]
struct Mailbox(AtomicU32);

// Aligned loads and stores. Proc1 alone writes.
unsafe impl rp1_proto::SharedSafe for Mailbox {}
#[shared]
static START_OTHER: Mailbox = Mailbox(AtomicU32::new(0));
#[shared]
static DONE: Mailbox = Mailbox(AtomicU32::new(0));

static ENTRIES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static STRAYS: AtomicU32 = AtomicU32::new(0);

fn observed(bits: u32) {
    match bits.checked_ilog2().and_then(|bit| bit.checked_sub(5)) {
        Some(channel) if channel < 4 && bits.is_power_of_two() => {
            let counter = &ENTRIES[channel as usize];
            counter.store(counter.load(Relaxed) + 1, Relaxed);
        }
        _ => STRAYS.store(STRAYS.load(Relaxed) + 1, Relaxed),
    }
}

#[entry(proc0)]
fn main0(mut core: Proc0, mut p: rp1::Proc0Resources) -> ! {
    let sys = rp1::platform::prepare(&mut core, p.platform).and_then(|prepared| prepared.start()).unwrap();
    unsafe { TRIGGER.write_volatile(0) };
    p.proc1.launch(&mut core).unwrap();
    #[cfg(not(feature = "reload-swapped"))]
    let token = p.pwm0;
    #[cfg(feature = "reload-swapped")]
    let token = p.pwm1;
    let mut channels = token.init(&sys.clocks).unwrap();
    for phase in [1, 2] {
        log!("PWM_RELOAD_READY phase={phase}\n").unwrap();
        wait_trigger(phase);
        channels = block(channels, &mut p.wait_timer, phase);
        START_OTHER
            .0
            .store(phase, core::sync::atomic::Ordering::Release);
        rp1_rt::send_event();
        while DONE.0.load(core::sync::atomic::Ordering::Acquire) != phase {
            rp1_rt::wait_for_event();
        }
        log!("PWM_RELOAD_END phase={phase}\n").unwrap();
    }
    park()
}

#[entry(proc1)]
fn main1(core: Proc1, mut p: rp1::Proc1Resources) -> ! {
    let clocks = Clocks::wait_from_proc0(&core, 10.millis()).unwrap();
    #[cfg(not(feature = "reload-swapped"))]
    let token = p.pwm1;
    #[cfg(feature = "reload-swapped")]
    let token = p.pwm0;
    other(token, &clocks, &mut p.wait_timer)
}

fn other<const N: u8>(token: Token<N, Irq<1>>, clocks: &Clocks, timer: &mut WaitTimer) -> ! {
    let mut channels = token.init(clocks).unwrap();
    for phase in [1, 2] {
        while START_OTHER.0.load(core::sync::atomic::Ordering::Acquire) != phase {
            rp1_rt::wait_for_event();
        }
        channels = block(channels, timer, phase);
        DONE.0.store(phase, core::sync::atomic::Ordering::Release);
        rp1_rt::send_event();
    }
    park()
}

fn wait_trigger(phase: u32) {
    while unsafe { TRIGGER.read_volatile() } != phase {
        core::hint::spin_loop();
    }
}

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

fn block<const N: u8, const CORE: u8>(
    channels: rp1_hal::pwm::Channels<N, Irq<CORE>>,
    timer: &mut WaitTimer,
    phase: u32,
) -> rp1_hal::pwm::Channels<N, Irq<CORE>> {
    rp1_hal::pwm::Channels {
        channel0: exercise(channels.channel0, timer, phase),
        channel1: exercise(channels.channel1, timer, phase),
        channel2: exercise(channels.channel2, timer, phase),
        channel3: exercise(channels.channel3, timer, phase),
    }
}

fn exercise<const N: u8, const C: u8, const CORE: u8>(
    mut channel: Channel<N, C, rp1_hal::pwm::Disabled, Irq<CORE>>,
    timer: &mut WaitTimer,
    phase: u32,
) -> Channel<N, C, rp1_hal::pwm::Disabled, Irq<CORE>> {
    channel.configure(Config::from_frequency(1.kHz())).unwrap();
    let mut running = channel.enable().unwrap();
    let timer_us = Timer::new();
    running
        .blocking(timer)
        .wait_reload_until(Deadline::after(3.millis()).unwrap())
        .unwrap();
    let mut last = timer_us.now_32().ticks();
    let start = last;
    let before = ENTRIES[C as usize].load(Relaxed);
    let stray = STRAYS.load(Relaxed);
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..SAMPLES {
        running
            .blocking(timer)
            .wait_reload_until(Deadline::after(3.millis()).unwrap())
            .unwrap();
        let now = timer_us.now_32().ticks();
        let elapsed = now.wrapping_sub(last);
        min = min.min(elapsed);
        max = max.max(elapsed);
        last = now;
    }
    let entries = ENTRIES[C as usize].load(Relaxed) - before;
    let strays = STRAYS.load(Relaxed) - stray;
    log!("PWM_RELOAD_PERIOD phase={phase} block={N} core={CORE} channel={C} n={SAMPLES} entries={entries} strays={strays} min={min} max={max} total={} mask={}\n",
            last.wrapping_sub(start), interrupt_mask::<N>()).unwrap();
    let mut disabled = running.disable().unwrap();
    disabled
        .configure(Config::from_frequency(50.Hz()))
        .unwrap();
    let mut running = disabled.enable().unwrap();
    deadlines(&mut running, timer, phase);
    running.disable().unwrap()
}

fn deadlines<const N: u8, const C: u8, const CORE: u8>(
    running: &mut Channel<N, C, Running, Irq<CORE>>,
    timer: &mut WaitTimer,
    phase: u32,
) {
    let clock = Timer::new();
    let counter = &ENTRIES[C as usize];
    running
        .blocking(timer)
        .wait_reload_until(Deadline::after(50.millis()).unwrap())
        .unwrap();
    let before = counter.load(Relaxed);
    let stray = STRAYS.load(Relaxed);
    let (mut min, mut max) = (u32::MAX, 0);
    for _ in 0..TIMEOUTS {
        let start = clock.now();
        assert_eq!(
            running
                .blocking(timer)
                .wait_reload_until(Deadline::at(start + 500.micros())),
            Err(WaitError::Timeout),
        );
        let elapsed = (clock.now() - start).ticks() as u32;
        min = min.min(elapsed);
        max = max.max(elapsed);
        assert_eq!(interrupt_mask::<N>(), 0);
        running
            .blocking(timer)
            .wait_reload_until(Deadline::after(50.millis()).unwrap())
            .unwrap();
    }
    let entries = counter.load(Relaxed) - before;
    let strays = STRAYS.load(Relaxed) - stray;
    log!("PWM_RELOAD_TIMEOUT phase={phase} block={N} core={CORE} channel={C} n={TIMEOUTS} entries={entries} strays={strays} min={min} max={max} mask={}\n", interrupt_mask::<N>()).unwrap();
    running
        .polling()
        .wait_reload_until(Deadline::after(50.millis()).unwrap())
        .unwrap();
    assert_eq!(counter.load(Relaxed) - before, entries);
}

fn interrupt_mask<const N: u8>() -> u32 {
    let base = 0x4009_8000 + usize::from(N) * 0x4000;
    unsafe { ((base + 0x58) as *const u32).read_volatile() }
}
