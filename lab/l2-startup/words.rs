//! Proc0's access to the link page, included by both images.
use rp1_hal::timer::Timer;
use rp1_proto::{LINK_START, barrier, lab};

fn word(offset: usize) -> *mut u32 {
    (LINK_START as usize + offset) as *mut u32
}

#[inline(always)]
pub fn read(offset: usize) -> u32 {
    unsafe { word(offset).read_volatile() }
}

/// Store and read back: whether the word now holds `value`.
#[inline(always)]
pub fn write(offset: usize, value: u32) -> bool {
    unsafe { word(offset).write_volatile(value) };
    barrier();
    read(offset) == value
}

/// Store a LAB word that only proc0 writes.
#[inline(always)]
pub fn set(slot: usize, value: u32) {
    write(lab::slot(slot), value);
}

/// Announce entry `call` of `enable` on the image of row `image`.
#[allow(dead_code)] // Row H5 has no counted call.
pub fn enter(image: u32, call: u32) {
    use ping_protocol::l2_startup::{CALLS, ENTERED, IMAGE};
    set(ENTERED, Timer::new().now_32().ticks());
    set(IMAGE, image);
    set(CALLS, call);
}
