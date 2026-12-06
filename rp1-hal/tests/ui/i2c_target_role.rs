use rp1_hal::{
    gpio::Pin,
    i2c::{Address7, Controller, I2c, Target},
    timer::Deadline,
};

type Pins = (Pin<12>, Pin<13>);

fn target(bus: &mut I2c<2, Pins, Target>, address: Address7, end: Deadline) {
    let _ = bus.polling().transaction_until(address, &mut [], end);
}

fn controller(bus: &mut I2c<2, Pins, Controller>, end: Deadline) {
    let _ = bus.polling().next_event_until(end);
}

fn main() {}
