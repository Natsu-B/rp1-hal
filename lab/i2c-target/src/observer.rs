//! Sample I²C3's raw interrupt levels while proc0 is preempted by SCMI.

use core::mem::MaybeUninit;
use rp1_hal::{
    fugit::ExtU32,
    timer::{Alarm, Timer},
};
use rp1_rt::{
    interrupt,
    interrupt::{Line, Priority},
};

static mut ALARM: MaybeUninit<Alarm<2>> = MaybeUninit::uninit();

pub(super) struct Observer(Line<28>);

impl Observer {
    pub fn new(alarm: Alarm<2>, mut line: Line<28>) -> Self {
        line.disable();
        line.set_priority(Priority::control::<2>());
        // TIMER_2 is exclusively owned by proc0 and disabled during initialization.
        unsafe { (&raw mut ALARM).write(MaybeUninit::new(alarm)) };
        Self(line)
    }

    pub fn start(&mut self) {
        let alarm = unsafe { (*(&raw mut ALARM)).assume_init_mut() };
        alarm.clear_interrupt();
        alarm.enable_interrupt();
        // Allow startup to finish even if a higher-priority SCMI IRQ is pending.
        alarm.try_arm(Timer::new().now_32() + 100.micros()).unwrap();
        self.0.enable();
    }

    pub fn stop(&mut self) {
        self.0.disable();
        let alarm = unsafe { (*(&raw mut ALARM)).assume_init_mut() };
        alarm.disable_interrupt();
        alarm.cancel();
        alarm.clear_interrupt();
        self.0.unpend();
    }
}

fn arm(alarm: &mut Alarm<2>) {
    alarm.try_arm(Timer::new().now_32() + 10.micros()).unwrap();
}

#[interrupt(proc0)]
fn TIMER_2() {
    let alarm = unsafe { (*(&raw mut ALARM)).assume_init_mut() };
    alarm.clear_interrupt();
    arm(alarm);
    // Avoid accessing the block before the initial target reset is released.
    if unsafe { (0x4001_4018 as *const u32).read_volatile() } & (1 << 10) != 0 {
        super::sample_sources(3, &super::RX_TIMER_LOW, &super::RD_TIMER_LOW);
    }
}
