// Without `unstable-deadman` the dead-man program cannot be installed: the allocation is never
// returned, and the dead-man is not part of the stable API.
fn install(pio: &rp1_hal::pio::PIO) {
    let _ = pio.install_dead_man();
}
fn main() {}
