#![no_std]
#![no_main]

rp1_rt::bind!();

#[cfg(not(feature = "periodic"))]
mod delay;
#[cfg(feature = "periodic")]
mod periodic;

fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}
