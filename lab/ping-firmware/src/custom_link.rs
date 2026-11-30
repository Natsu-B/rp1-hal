use crate::rp1;
use rp1_rt::interrupt;

#[interrupt(proc0)]
fn IO_BANK0() {
    // This hook owns GPIO24's force. Startup on GPIO26 is handled independently.
    unsafe { rp1::Doorbell0::new() }.ack_and_signal();
}

#[interrupt(proc1)]
fn IO_BANK0() {
    // The generated dispatcher services the startup kick before this hook.
    unsafe { rp1::Doorbell1::new() }.ack_and_signal();
}
