//! Raw accesses of the probe: one instruction per access, so that the order written in the rows
//! is the order the core issues.

/// GPIO12, the pin whose words both cores store in P2 (IO_BANK0 CTRL and PADS_BANK0).
pub const CTRL12: usize = 0x400d_0004 + 12 * 8;
pub const PAD12: usize = 0x400f_0004 + 12 * 4;
/// GPIO22, joined to GPIO12 by the bench's 1 kΩ loopback: an input, never stored after set-up.
pub const CTRL22: usize = 0x400d_0004 + 22 * 8;

pub const SYST_CSR: usize = 0xe000_e010;
pub const SYST_RVR: usize = 0xe000_e014;
pub const SYST_CVR: usize = 0xe000_e018;
pub const ICSR: usize = 0xe000_ed04;
pub const PENDSTSET: u32 = 1 << 26;
pub const PENDSTCLR: u32 = 1 << 25;
/// SHPR3 byte 3: the SysTick priority, `2 << 5` when rp1-rt set it.
pub const SHPR3_SYSTICK: usize = 0xe000_ed23;
pub const NVIC_IPR: usize = 0xe000_e400;

#[inline(always)]
pub fn read(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

#[inline(always)]
pub fn write(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

#[inline(always)]
pub fn read8(address: usize) -> u8 {
    unsafe { (address as *const u8).read_volatile() }
}

#[inline(always)]
pub fn write8(address: usize, value: u8) {
    unsafe { (address as *mut u8).write_volatile(value) }
}

#[inline(always)]
pub fn dsb() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// SEV without the DSB that `rp1_rt::send_event` puts before it (the EV control).
#[inline(always)]
pub fn sev() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("sev", options(nostack, preserves_flags));
    }
}

#[inline(always)]
pub fn wfe() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("wfe", options(nostack, preserves_flags));
    }
}

/// `n` turns of a two-instruction loop (at least one).
#[inline(always)]
pub fn delay(n: u32) {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!(
            "1:",
            "subs {0}, #1",
            "bne 1b",
            inout(reg) n.max(1) => _,
            options(nomem, nostack),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    core::hint::black_box(n);
}

/// The active exception number (IPSR).
#[inline(always)]
pub fn ipsr() -> u32 {
    #[cfg(target_arch = "arm")]
    {
        let value: u32;
        unsafe {
            core::arch::asm!("mrs {}, ipsr", out(reg) value, options(nomem, nostack, preserves_flags))
        };
        value
    }
    #[cfg(not(target_arch = "arm"))]
    0
}

/// PRIMASK set, without restoring: the caller clears it with [`unmask`].
#[inline(always)]
pub fn mask() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsid i", options(nostack, preserves_flags));
    }
}

#[inline(always)]
pub fn unmask() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsie i", options(nostack, preserves_flags));
    }
}

/// The 1 MHz TIMER, low word.
#[inline(always)]
pub fn now_us() -> u32 {
    rp1_hal::timer::Timer::new().now_32().ticks()
}

/// Busy-wait `us` microseconds of the TIMER with interrupts as they are.
pub fn wait_us(us: u32) {
    let start = now_us();
    while now_us().wrapping_sub(start) < us {
        core::hint::spin_loop();
    }
}

/// SysTick free-running on clk_sys without its exception, as a cycle counter (counts down).
pub fn cycles_start() {
    write(SYST_CSR, 0);
    write(SYST_RVR, 0xff_ffff);
    write(SYST_CVR, 0);
    write(SYST_CSR, 0b101);
}

#[inline(always)]
pub fn cycles() -> u32 {
    0xff_ffff - read(SYST_CVR)
}

pub fn cycles_since(start: u32) -> u32 {
    cycles().wrapping_sub(start) & 0xff_ffff
}
