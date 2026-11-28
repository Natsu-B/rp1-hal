#[path = "commands.rs"]
mod commands;

#[cfg(any(feature = "ping-control", feature = "ping-control-local"))]
#[path = "control.rs"]
pub mod control;

#[cfg(feature = "ping-wait-api")]
#[path = "wait_probe.rs"]
mod wait_probe;

pub struct Probe {
    delayed: u32,
    #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
    pub host_irq: rp1_link::notify::VectorOwner,
    #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
    idle: Option<Idle>,
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
struct Idle {
    started: u32,
    slept: u32,
    returns: u32,
    longest: u32,
    scans: u32,
    alarm_compare: u32,
    timer_retries: u32,
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
use {
    crate::rp1,
    core::sync::atomic::{AtomicBool, Ordering},
    rp1_hal::{
        platform::Pcie,
        timer::{Deadline, WaitTimer},
    },
    rp1_link::notify::VectorOwner,
};
#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
struct PanicFlag(AtomicBool);
// Proc1 stores and proc0 loads; neither uses an exclusive access to shared SRAM.
#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
unsafe impl rp1_proto::SharedSafe for PanicFlag {}
#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::shared]
static PROC0_PANIC: PanicFlag = PanicFlag(AtomicBool::new(false));

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
pub fn service_proc0() {
    if PROC0_PANIC.0.load(Ordering::Acquire) {
        panic!("ping test proc0");
    }
    #[cfg(feature = "ping-control")]
    control::service();
}

// Keep terminal scans and UART formatting out of the ISRAM service loop.
#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::cold]
fn stop(probe: &mut Probe) -> ! {
    rp1_rt::status::__record_stop_before_park(1);
    probe.host_irq.pulse_terminals().expect("stop wake failed");
    rp1_rt::status::stop(1);
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::cold]
fn report_idle(idle: Idle) {
    let _ = rp1_hal::log!(
        "RP1_IDLE wall_us={} wfe_us={} returns={} longest_us={}\n",
        now().wrapping_sub(idle.started),
        idle.slept,
        idle.returns,
        idle.longest
    );
    let _ = rp1_hal::log!(
        "RP1_FULL_SERVICE scans={} wfe_returns={} timer_retries={}\n",
        idle.scans,
        idle.returns,
        idle.timer_retries
    );
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
fn proc0_terminal() -> bool {
    use rp1_proto::{LINK_START, status};
    let address = LINK_START as usize + status::BLOCKS[0] + status::STATE;
    let state = unsafe { (address as *const u32).read_volatile() };
    status::CoreState::from_word(state).is_terminal()
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::cold]
fn service_terminals(probe: &mut Probe) {
    let _ = probe.host_irq.pulse_terminals();
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::cold]
fn report_channel_error(error: rp1_link::Error) {
    let _ = rp1_hal::log!("channel stopped: {error}\n");
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::cold]
fn report_pulse_failure(failures: u32) {
    let _ = rp1_hal::log!("PING_PULSE_FAILURES count={}\n", failures);
}

impl Probe {
    #[cfg(any(feature = "legacy", feature = "ping-poll"))]
    pub fn new() -> Self {
        Self { delayed: 0 }
    }

    #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
    pub fn new(host_irq: rp1_link::notify::VectorOwner) -> Self {
        Self {
            delayed: 0,
            host_irq,
            idle: None,
        }
    }

    #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
    pub fn sleep(&mut self) {
        if let Some(idle) = &mut self.idle {
            let before = now();
            rp1_rt::wait_for_event();
            let elapsed = now().wrapping_sub(before);
            idle.slept += elapsed;
            idle.longest = idle.longest.max(elapsed);
            idle.returns += 1;
        } else {
            rp1_rt::wait_for_event();
        }
    }

    pub fn reply(&mut self, value: u32) -> u32 {
        match value {
            #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
            commands::STOP => stop(self),
            #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
            commands::FAULT => {
                pause();
                // A local configurable UsageFault in proc1 thread mode.
                unsafe { core::arch::asm!("udf #0", options(nomem, nostack, noreturn)) }
            }
            #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
            commands::PROC0_PANIC => {
                PROC0_PANIC.0.store(true, Ordering::Release);
                rp1_rt::send_event();
                // Leave the request without a reply so Linux observes terminal delivery.
                value
            }
            #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
            commands::IDLE_BEGIN => {
                self.idle = Some(Idle {
                    started: now(),
                    slept: 0,
                    returns: 0,
                    longest: 0,
                    scans: 0,
                    alarm_compare: wait_alarm_compare(),
                    timer_retries: 0,
                });
                value
            }
            #[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
            commands::IDLE_END => {
                if let Some(idle) = self.idle.take() {
                    report_idle(idle);
                }
                value
            }
            #[cfg(any(feature = "ping-control", feature = "ping-control-local"))]
            commands::CONTROL_NO_IPC | commands::CONTROL_IPC => {
                control::request(value);
                value
            }
            commands::COUNT => self.delayed,
            commands::PANIC => {
                pause();
                panic!("ping test");
            }
            value if value & commands::DELAY != 0 => {
                pause();
                self.delayed += 1;
                value
            }
            value => value,
        }
    }
}

fn pause() {
    let timer = rp1_hal::timer::Timer::new();
    let start = timer.now_32().ticks();
    while timer.now_32().ticks().wrapping_sub(start) < 2_000 {
        core::hint::spin_loop();
    }
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
fn wait_alarm_compare() -> u32 {
    // ALARM2 belongs to proc1's one-shot wait context in both lab profiles.
    use rp1_hal::pac::{TIMER, generated::timer::RegisterBlock};
    unsafe { &*TIMER::PTR.cast::<RegisterBlock>() }
        .alarm(2)
        .read()
        .bits()
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
fn now() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
pub fn enable_startup(
    pcie: &mut Pcie,
    mut irq: rp1::proc0_irq::IO_BANK0,
    mut timer: WaitTimer,
    end: Deadline,
) {
    let mut context = timer.thread_context().unwrap();
    if rp1::link::enable(pcie, &mut irq, &mut context, end).is_err() {
        park_after_startup_error();
    }
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
pub fn open_and_run(
    link: rp1::link::Proc1LinkInit,
    mut irq: rp1::proc1_irq::IO_BANK0,
    mut timer: WaitTimer,
    end: Deadline,
    owner: VectorOwner,
) -> ! {
    let mut context = timer.thread_context().unwrap();
    match link.open_until(&mut irq, &mut context, end) {
        Ok(link) => run_wake(link, owner, &mut context),
        Err(_) => park_after_startup_error(),
    }
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
fn park_after_startup_error() -> ! {
    // Leave the committed startup diagnosis visible to Linux.
    loop {
        rp1_rt::wait_for_event();
    }
}

#[cfg(not(any(feature = "legacy", feature = "ping-poll")))]
#[rp1_rt::isram]
fn run_wake(
    link: rp1::link::Proc1Link,
    owner: VectorOwner,
    _context: &mut rp1_hal::timer::WaitContext<'_>,
) -> ! {
    use rp1_link::Progress;

    let mut ping = link.ping;
    let mut channel = Some(link.channel);
    let (mut dropped_tx, mut dropped_rx) = link.dropped.split();
    let mut probe = Probe::new(owner);
    let mut pulse_failures = 0;
    let mut credit_failures = 0;
    loop {
        if let Some(idle) = &mut probe.idle {
            idle.scans += 1;
            let compare = wait_alarm_compare();
            idle.timer_retries += u32::from(compare != idle.alarm_compare);
            idle.alarm_compare = compare;
        }
        let progress = ping
            .serve(8, |value| probe.reply(value))
            .expect("ping serve failed");
        if proc0_terminal() {
            service_terminals(&mut probe);
        }
        #[cfg(feature = "ping-control-local")]
        control::service();
        let mut service_fence = None;
        let drop_progress = dropped_rx
            .drain(8, |value| match value {
                commands::PROC0_PANIC => {
                    probe.reply(value);
                }
                commands::SERVICE_FENCE => service_fence = Some(value),
                #[cfg(feature = "ping-wait-api")]
                commands::WAIT_RPC
                | commands::WAIT_RX
                | commands::WAIT_TX
                | commands::WAIT_TX_DROP => service_fence = Some(value),
                _ => {
                    dropped_tx.push(&value).expect("drop probe reply");
                    rp1_link::flush_window();
                }
            })
            .expect("drop probe drain");
        #[cfg(feature = "ping-wait-api")]
        if let Some(command) = service_fence.filter(|command| {
            matches!(
                *command,
                commands::WAIT_RPC | commands::WAIT_RX | commands::WAIT_TX | commands::WAIT_TX_DROP
            )
        }) {
            dropped_tx.send(&command).expect("wait probe command");
            wait_probe::run(command, &mut ping, &mut channel, &mut dropped_tx, _context);
            continue;
        }
        let mut more = progress == Progress::More || drop_progress == Progress::More;
        if let Some(endpoint) = channel.as_mut() {
            match endpoint.respond(8, |nonce| {
                if nonce == commands::CREDIT_RESUMED {
                    service_fence = Some(nonce);
                }
                if nonce == commands::RESTART_COMMAND {
                    probe.delayed += 1;
                }
                nonce
            }) {
                Ok(Progress::More) => more = true,
                Ok(Progress::Idle) => {}
                Err(error) => {
                    report_channel_error(error);
                    channel = None;
                }
            }
        }
        if let Some(fence) = service_fence {
            dropped_tx.send(&fence).expect("channel probe reply");
        }
        let failures = ping.pulse_failures();
        if pulse_failures != failures {
            pulse_failures = failures;
            report_pulse_failure(failures);
            let _ = ping.retry_notification();
        }
        if let Some(endpoint) = &mut channel {
            let count = endpoint.credit_pulse_failures();
            if count != credit_failures {
                credit_failures = count;
                report_pulse_failure(count);
                let _ = endpoint.retry_credit();
            }
        }
        // Endpoints share the doorbell. Check each one before sleeping.
        if !more {
            probe.sleep();
        }
    }
}
