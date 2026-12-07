//! Helpers that several lab images share: raw register access, a stage-tagged result,
//! bounded polling, the checksummed UART0 writer, PIO and DMA debug register addresses, the
//! stack watermark and the PCIe status nonce.
#![no_std]

pub mod regs;
pub mod stack_watermark;
pub mod status_nonce;
pub mod uart0;

use rp1_hal::timer::Timer;

/// A lab step's result: the failed stage's name.
pub type Checked<T> = Result<T, &'static str>;

pub fn check(condition: bool, stage: &'static str) -> Checked<()> {
    condition.then_some(()).ok_or(stage)
}

/// Poll `probe` until it holds, or fail after `us` microseconds.
pub fn until(mut probe: impl FnMut() -> bool, us: u32) -> Checked<()> {
    let start = tick();
    while !probe() {
        check(elapsed(start, tick()) < us, "fifo deadline")?;
    }
    Ok(())
}

pub fn tick() -> u32 {
    Timer::new().now_32().ticks()
}

pub fn elapsed(start: u32, end: u32) -> u32 {
    end.wrapping_sub(start)
}

/// Sleep forever, waking only for events.
pub fn park() -> ! {
    loop {
        rp1_rt::wait_for_event();
    }
}

/// Read a 32-bit register.
///
/// # Safety
/// `address` is a mapped, 4-byte aligned device register that this core may read now: no
/// driver or other core relies on the read having no side effect.
pub unsafe fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

/// Write a 32-bit register, then order the write before later accesses.
///
/// # Safety
/// `address` is a mapped, 4-byte aligned device register that this core owns for the write:
/// no driver or other core uses it concurrently.
pub unsafe fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) };
    rp1_proto::barrier();
}
