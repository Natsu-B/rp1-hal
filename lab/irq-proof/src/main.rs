//! The proc1 image tests local interrupt routing and the down1 IRQ ring.
//! The local-i2c image keeps the raw proc0 wrapper separate from the link wait timer.
//! The proc0-link image runs the TIMER_0, down0, events0 and tick0 proofs.
#![no_std]
#![no_main]

rp1_rt::bind!();

mod cs_stats;
#[cfg(not(feature = "local-i2c"))]
#[path = "../../irq_message.rs"]
mod irq_message;
#[cfg(feature = "local-i2c")]
mod local_i2c;
#[cfg(not(any(feature = "proc0-link", feature = "local-i2c")))]
mod proc0;
#[cfg(feature = "proc0-link")]
mod proc0_link;
#[cfg(not(any(feature = "proc0-link", feature = "local-i2c")))]
mod proc1;
#[cfg(not(any(feature = "proc0-link", feature = "local-i2c")))]
mod proc1_link;
mod proof;
#[cfg(not(feature = "local-i2c"))]
mod rings;
#[cfg(not(feature = "local-i2c"))]
mod stack;

#[cfg(not(feature = "local-i2c"))]
type Sample = [u32; 4];
#[cfg(not(feature = "local-i2c"))]
type Control = [u32; 16];
#[cfg(not(any(feature = "proc0-link", feature = "local-i2c")))]
type Bulk = [u32; 262144];

/// Mix timings from this boot. The verifier also identifies the boot on the Linux console.
fn make_nonce(seeds: [u32; 3]) -> u32 {
    seeds.iter().fold(0x811c_9dc5u32, |hash, seed| {
        (hash ^ seed).wrapping_mul(0x0100_0193)
    })
}
