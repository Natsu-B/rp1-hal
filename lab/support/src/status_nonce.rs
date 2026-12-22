//! Shared by the standalone PWM and SCMI lab images. The link scratch word is lab-only.
use rp1_hal::{platform::InitReport, timer::Timer};

// Link page + 0x3ed0. The SCMI lab uses +0x3ec8 and +0x3ecc for its trigger and ACK.
pub const WORD: *mut u32 =
    (rp1_proto::LINK_START as usize + rp1_proto::lab::slot(0x30)) as *mut u32;

pub fn publish(report: &InitReport) -> u32 {
    let nonce = [
        report.perstn_wait_us,
        report.link_wait_us,
        Timer::new().now_32().ticks(),
    ]
    .into_iter()
    .fold(0x811c_9dc5u32, |hash, sample| {
        (hash ^ sample).wrapping_mul(0x0100_0193)
    })
    .clamp(1, u32::MAX - 1);
    unsafe { WORD.write_volatile(nonce) };
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
    nonce
}
