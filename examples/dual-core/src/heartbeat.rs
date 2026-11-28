use crate::rp1;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use rp1_hal::{
    fugit::{ExtU32, TimerInstantU32},
    log,
    timer::{Alarm, Timer},
};
use rp1_rt::{
    interrupt,
    interrupt::{AlarmIrq, Binding, Slot},
};

// Proc0 installs the alarm before enabling the IRQ. Only the handler writes TICKS.
static ALARM0: Slot<Option<Alarm<0>>, 0> = Slot::empty();
static TICKS: AtomicU32 = AtomicU32::new(0);

#[interrupt(proc0)]
fn TIMER_0() {
    ALARM0.with(|alarm| {
        alarm.clear_interrupt();
        alarm.try_arm(next_tick()).unwrap();
    });
    TICKS.store(TICKS.load(Relaxed) + 1, Relaxed);
    rp1_rt::status::beat();
    #[cfg(not(any(feature = "link-wake", feature = "ping-poll")))]
    // Wake the legacy channel service after old clients free reply slots.
    rp1_rt::send_event();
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
