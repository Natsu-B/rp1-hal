//! PIO ownership and motion-control fixture.
#![no_std]
#![no_main]

#[cfg(feature = "motion")]
mod motion;
#[cfg(not(feature = "motion"))]
mod ownership;

include!("../../ping-word.rs");
rp1_rt::bind!();
