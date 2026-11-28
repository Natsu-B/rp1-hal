use rp1_hal::{
    gpio::Pin,
    i2c::{Controller, I2c, Target},
    timer::Deadline,
};

type Pins = (Pin<12>, Pin<13>);

fn target(bus: &mut I2c<2, Pins, Target>) {
    bus.polling();
}

fn controller(bus: &mut I2c<2, Pins, Controller>, end: Deadline) {
    bus.next_event_polling_until(end);
}

fn main() {}
