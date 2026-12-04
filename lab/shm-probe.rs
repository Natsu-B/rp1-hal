//! The pre-Ready, whole-reservation readback used by the SHM hardware gates.
use core::fmt;
use rp1_hal::{platform::Pcie, timer::Timer};
use rp1_proto::{LINK_START, SHM_WINDOW, barrier, link, note::ShmArea};

#[path = "shm-probe-words.rs"]
mod words;

fn read(offset: usize) -> u32 {
    unsafe { ((LINK_START as usize + offset) as *const u32).read_volatile() }
}

/// Called only by proc0 before the startup transaction. A normal client can request startup
/// directly. The regression client waits for the probe result before it requests startup.
pub fn before_startup(
    pcie: &mut Pcie,
    area: ShmArea,
    mut service: impl FnMut(),
    write_log: impl Fn(fmt::Arguments<'_>) -> fmt::Result,
) {
    let mut probed = false;
    while read(link::SHM_REQUEST) == 0 && read(link::SHM_STATUS) == 0 {
        if !probed && read(words::REQUEST) == words::PROBE {
            probed = true;
            // SAFETY: this is the validated NOTE reservation, mapped only for this lab probe.
            let result = unsafe { pcie.__map_shm_for_probe(area.phys, area.size) };
            let errors = match result {
                Ok(()) => readback(area.size, &write_log),
                Err(_) => 1,
            };
            let status = if errors == 0 {
                words::PASS
            } else {
                words::FAIL
            };
            barrier();
            unsafe { ((LINK_START as usize + words::RESULT) as *mut u32).write_volatile(status) };
            barrier();
        }
        service();
    }
}

#[inline(never)]
fn readback(size: u32, write_log: &impl Fn(fmt::Arguments<'_>) -> fmt::Result) -> u32 {
    let words = size as usize / 4;
    let pointer = SHM_WINDOW as *mut u32;
    let timer = Timer::new();
    let start = timer.now_32();
    for i in 0..words {
        unsafe { pointer.add(i).write_volatile(i as u32 ^ 0xa596_c33c) };
    }
    unsafe { rp1_link::__flush_probe_window() };
    let mut errors = 0;
    for i in 0..words {
        if unsafe { pointer.add(i).read_volatile() } != (i as u32 ^ 0xa596_c33c) {
            errors += 1;
        }
    }
    write_log(format_args!(
        "WINDOW bytes={} words={} errors={} us={} first=0x81000000 last=0x{:x}\n",
        size,
        words,
        errors,
        (timer.now_32() - start).ticks(),
        SHM_WINDOW + size - 4,
    ))
    .unwrap();
    errors
}
