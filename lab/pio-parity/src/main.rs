//! PIO ownership and motion-control fixture.
#![no_std]
#![no_main]

#[cfg(feature = "motion")]
mod motion;
#[cfg(not(feature = "motion"))]
mod ownership;

type PingWord = u32;
rp1_rt::bind!();
