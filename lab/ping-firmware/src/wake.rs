//! The wake probe of `ping-wake`, `ping-control`, `ping-control-local` and `ping-wait-api`:
//! proc1 serves the link with the link-wake vector and sleeps when every endpoint is idle.
//!
//! Requests on `ping`: delayed replies and their count, a panic or fault on proc1, a panic on
//! proc0, a terminal stop, and an idle window that reports the time asleep (`RP1_IDLE`). The
//! `dropped` channel echoes values, takes the proc0 panic request and the fences. An image adds
//! commands through [`Extension`].
use core::sync::atomic::{AtomicBool, Ordering};
use ping_protocol::commands;
use rp1_hal::timer::WaitContext;
use rp1_link::{
    Progress,
    notify::{HostIrq, VectorOwner, WakeDoorbell},
};

pub use crate::poll::pause;

/// The endpoints of the wake declarations: proc1 serves them on doorbell 27.
pub type Ping = rp1_link::Server<u32, u32, HostIrq, WakeDoorbell<27, 1>>;
pub type Channel = rp1_link::Channel<u32, u32, HostIrq, WakeDoorbell<27, 1>>;

/// The generated `Proc1Link` of a wake declaration: its three endpoints.
pub trait Link {
    fn into_parts(self) -> (Ping, Channel, Channel);
}

/// What an image adds to the service loop of [`run`].
pub trait Extension {
    /// Answer a `ping` request that the probe does not know. Checked first.
    fn reply(&mut self, _value: u32) -> Option<u32> {
        None
    }
    /// Once per pass of the service loop, after `ping`.
    fn service(&mut self) {}
    /// Whether a value on `dropped` is a wait command for [`Extension::run_wait`].
    fn is_wait(&self, _value: u32) -> bool {
        false
    }
    /// Run a wait command after its acknowledgement was sent on `dropped`.
    fn run_wait(
        &mut self,
        _command: u32,
        _ping: &mut Ping,
        _channel: &mut Option<Channel>,
        _reply: &mut rp1_link::RingTx<u32, HostIrq>,
        _context: &mut WaitContext<'_>,
    ) {
    }
}

/// The plain wake probe.
pub struct Plain;
impl Extension for Plain {}

pub struct Probe<E> {
    delayed: u32,
    pub host_irq: VectorOwner,
    idle: Option<Idle>,
    extension: E,
}

struct Idle {
    started: u32,
    slept: u32,
    returns: u32,
    longest: u32,
    scans: u32,
    alarm_compare: u32,
    timer_retries: u32,
}

struct PanicFlag(AtomicBool);
// Proc1 stores and proc0 loads; neither uses an exclusive access to shared SRAM.
unsafe impl rp1_proto::SharedSafe for PanicFlag {}
#[rp1_rt::shared]
static PROC0_PANIC: PanicFlag = PanicFlag(AtomicBool::new(false));

/// Proc0's part: panic when proc1 relays the proc0 panic request.
pub fn service_proc0() {
    if PROC0_PANIC.0.load(Ordering::Acquire) {
        panic!("ping test proc0");
    }
}

// Keep terminal scans and UART formatting out of the ISRAM service loop.
#[rp1_rt::cold]
fn stop<E>(probe: &mut Probe<E>) -> ! {
    rp1_rt::status::__record_stop_before_park(1);
    probe.host_irq.pulse_terminals().expect("stop wake failed");
    rp1_rt::status::stop(1);
}

#[rp1_rt::cold]
fn report_idle(idle: Idle) {
    let _ = log!(
        "RP1_IDLE wall_us={} wfe_us={} returns={} longest_us={}\n",
        now().wrapping_sub(idle.started),
        idle.slept,
        idle.returns,
        idle.longest
    );
    let _ = log!(
        "RP1_FULL_SERVICE scans={} wfe_returns={} timer_retries={}\n",
        idle.scans,
        idle.returns,
        idle.timer_retries
    );
}

fn proc0_terminal() -> bool {
    use rp1_proto::{LINK_START, status};
    let address = LINK_START as usize + status::BLOCKS[0] + status::STATE;
    let state = unsafe { (address as *const u32).read_volatile() };
    status::CoreState::from_word(state).is_terminal()
}

#[rp1_rt::cold]
fn service_terminals<E>(probe: &mut Probe<E>) {
    let _ = probe.host_irq.pulse_terminals();
}

#[rp1_rt::cold]
fn report_channel_error(error: rp1_link::Error) {
    let _ = log!("channel stopped: {error}\n");
}

#[rp1_rt::cold]
fn report_pulse_failure(failures: u32) {
    let _ = log!("PING_PULSE_FAILURES count={}\n", failures);
}

impl<E: Extension> Probe<E> {
    pub fn new(host_irq: VectorOwner, extension: E) -> Self {
        Self {
            delayed: 0,
            host_irq,
            idle: None,
            extension,
        }
    }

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
        if let Some(reply) = self.extension.reply(value) {
            return reply;
        }
        match value {
            commands::STOP => stop(self),
            commands::FAULT => {
                pause();
                // A local configurable UsageFault in proc1 thread mode.
                unsafe { core::arch::asm!("udf #0", options(nomem, nostack, noreturn)) }
            }
            commands::PROC0_PANIC => {
                PROC0_PANIC.0.store(true, Ordering::Release);
                rp1_rt::send_event();
                // Leave the request without a reply so Linux observes terminal delivery.
                value
            }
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
            commands::IDLE_END => {
                if let Some(idle) = self.idle.take() {
                    report_idle(idle);
                }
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

fn wait_alarm_compare() -> u32 {
    // ALARM2 belongs to proc1's one-shot wait context in the wake declarations.
    use rp1_hal::pac::{TIMER, generated::timer::RegisterBlock};
    unsafe { &*TIMER::PTR.cast::<RegisterBlock>() }
        .alarm(2)
        .read()
        .bits()
}

fn now() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

/// Leave the committed startup diagnosis visible to Linux.
pub fn park_after_startup_error() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

/// Serve the attached endpoints on proc1 until a terminal request.
#[rp1_rt::isram]
pub fn run<L: Link, E: Extension>(
    link: L,
    owner: VectorOwner,
    context: &mut WaitContext<'_>,
    extension: E,
) -> ! {
    let (mut ping, channel, dropped) = link.into_parts();
    let mut channel = Some(channel);
    let (mut dropped_tx, mut dropped_rx) = dropped.split();
    let mut probe = Probe::new(owner, extension);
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
        probe.extension.service();
        let mut service_fence = None;
        let drop_progress = dropped_rx
            .drain(8, |value| match value {
                commands::PROC0_PANIC => {
                    probe.reply(value);
                }
                commands::SERVICE_FENCE => service_fence = Some(value),
                value if probe.extension.is_wait(value) => service_fence = Some(value),
                _ => {
                    dropped_tx.push(&value).expect("drop probe reply");
                    rp1_link::flush_window();
                }
            })
            .expect("drop probe drain");
        if let Some(command) = service_fence.filter(|command| probe.extension.is_wait(*command)) {
            dropped_tx.send(&command).expect("wait probe command");
            probe
                .extension
                .run_wait(command, &mut ping, &mut channel, &mut dropped_tx, context);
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
