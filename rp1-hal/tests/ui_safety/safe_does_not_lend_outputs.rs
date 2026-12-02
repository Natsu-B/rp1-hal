//! `Safe` keeps its outputs: no field, no `&mut T`, no way back to `T`.
use rp1_hal::{gpio::{Output, Pin}, safety::Safe};

fn borrow(safe: &mut Safe<Pin<7, Output>>) -> &mut Pin<7, Output> {
    &mut safe.outputs
}

fn take(safe: Safe<Pin<7, Output>>) -> Pin<7, Output> {
    safe.into_inner()
}

fn main() {}
