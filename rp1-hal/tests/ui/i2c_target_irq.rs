use rp1_hal::{
    gpio::Pin,
    i2c::{I2c, Target},
    timer::{Deadline, WaitTimer},
};

fn unmanaged(bus: &mut I2c<2, (Pin<12>, Pin<13>), Target>, timer: &mut WaitTimer, end: Deadline) {
    let _ = bus.blocking(timer).next_event_until(end);
}

fn main() {}
