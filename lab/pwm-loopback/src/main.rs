//! PWM0 loopback: GPIO12 -> GPIO22 and GPIO13 -> GPIO23 (inputs only). See docs/pwm.md.
#![no_std]
#![no_main]
#[cfg(not(feature = "reload-test"))]
include!("waveform.rs");
#[cfg(feature = "reload-test")]
include!("reload.rs");
