//! `Safe` keeps its outputs: no field, no `&mut T`, no way back to `T`.
use rp1_hal::safety::{GpioOutput, Safe};

fn borrow(safe: &mut Safe<GpioOutput<7, true>>) -> &mut GpioOutput<7, true> {
    &mut safe.outputs
}

fn take(safe: Safe<GpioOutput<7, true>>) -> GpioOutput<7, true> {
    safe.into_inner()
}

fn main() {}
