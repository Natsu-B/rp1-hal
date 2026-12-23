//! With a lease every command names its arm, and the owner cannot arm by itself. Without one
//! there is no arm to name.
use rp1_hal::safety::{GpioOutput, Leased, PinState, Safe};

type Lamp = GpioOutput<7, true>;

fn leased(safe: &mut Safe<Lamp, Leased>) {
    safe.arm_local();
    let _ = safe.drive_local(|| PinState::High);
}

fn local(safe: &mut Safe<Lamp>) {
    let _ = safe.drive(1, || PinState::High);
}

fn main() {}
