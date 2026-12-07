//! Proc0's one-second heartbeat on ALARM0. The image binds `TIMER_0` to [`on_alarm`].
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use rp1_hal::{
    fugit::{ExtU32, TimerInstantU32},
    timer::{Alarm, Timer},
};
use rp1_rt::interrupt::{AlarmIrq, Binding, Slot};

// Proc0 installs the alarm before enabling the IRQ. Only the handler writes TICKS.
static ALARM0: Slot<Option<Alarm<0>>, 0> = Slot::empty();
static TICKS: AtomicU32 = AtomicU32::new(0);

/// The body of proc0's `TIMER_0` handler.
pub fn on_alarm() {
    ALARM0.with(|alarm| {
        alarm.clear_interrupt();
        alarm.try_arm(next_tick()).unwrap();
    });
    TICKS.store(TICKS.load(Relaxed) + 1, Relaxed);
    rp1_rt::status::beat();
}

fn next_tick() -> TimerInstantU32<1_000_000> {
    Timer::new().now_32() + 1.secs()
}

pub struct Heartbeat(u32);

impl Heartbeat {
    pub fn start(mut alarm: Alarm<0>, mut irq: Binding<AlarmIrq<0>, 26, 0>) -> Self {
        alarm.enable_interrupt();
        alarm.try_arm(next_tick()).unwrap();
        ALARM0.put(alarm).ok().unwrap();
        irq.enable();
        Self(0)
    }

    pub fn report(&mut self) {
        let ticks = TICKS.load(Relaxed);
        if ticks != self.0 {
            self.0 = ticks;
            log!("proc0 tick {}\n", ticks).unwrap();
        }
    }
}
