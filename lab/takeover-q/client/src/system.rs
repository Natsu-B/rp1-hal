//! Clock, CPU placement, and the last store of an owner together with its release.
use crate::plan::Row;
use std::io;

/// The clock of all time stamps, in its own ticks. The `isb` keeps the CPU from reading the counter
/// before the instructions ahead of it.
#[cfg(target_arch = "aarch64")]
pub fn ticks() -> u64 {
    let now;
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) now, options(nostack)) };
    now
}
#[cfg(not(target_arch = "aarch64"))]
pub fn ticks() -> u64 {
    let mut now = unsafe { std::mem::zeroed::<libc::timespec>() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}
pub fn ns(ticks: u64) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        let hz: u64;
        unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
        (u128::from(ticks) * 1_000_000_000 / u128::from(hz)) as u64
    }
    #[cfg(not(target_arch = "aarch64"))]
    ticks
}
pub fn now_ns() -> u64 {
    ns(ticks())
}

/// Time since `start`, and 0 if the clock has not reached it.
pub fn since_ns(start: u64) -> u64 {
    now_ns().saturating_sub(start)
}

pub fn pin(cpu: u8) -> io::Result<()> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    unsafe { libc::CPU_SET(cpu.into(), &mut set) };
    if unsafe { libc::sched_setaffinity(0, size_of_val(&set), &set) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub fn cpu() -> u8 {
    unsafe { libc::sched_getcpu() as u8 }
}
/// Die with the parent, so that no process of a run outlives its supervisor.
pub fn die_with_parent() {
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
}

/// A system call with its registers prepared: the release that follows the last store.
#[derive(Clone, Copy)]
pub struct Release {
    number: usize,
    arguments: [usize; 3],
}
impl Release {
    /// `range` must stay valid until the call.
    pub fn new(row: Row, lock: i32, range: &libc::flock) -> Self {
        match row {
            Row::Exit => Self {
                number: libc::SYS_kill as usize,
                arguments: [std::process::id() as usize, libc::SIGKILL as usize, 0],
            },
            Row::Unlock => Self {
                number: libc::SYS_fcntl as usize,
                arguments: [
                    lock as usize,
                    libc::F_OFD_SETLK as usize,
                    std::ptr::from_ref(range) as usize,
                ],
            },
        }
    }
}

/// Save the clock, make one store, release. Nothing lies between the store and the system
/// call: `cut_order.py` checks that in the linked program.
#[cfg(target_arch = "aarch64")]
macro_rules! cut {
    ($name:ident, $type:ty, $store:literal) => {
        /// # Safety
        /// `at` is mapped and aligned for the value, `stamp` is valid, and the system call is
        /// one of [`Release`].
        #[inline(never)]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            at: *mut $type,
            value: $type,
            stamp: *mut u64,
            release: &Release,
        ) -> isize {
            let result: isize;
            unsafe {
                core::arch::asm!(
                    "mrs {now}, cntvct_el0",
                    "str {now}, [{stamp}]",
                    $store,
                    "svc #0",
                    now = out(reg) _,
                    stamp = in(reg) stamp,
                    at = in(reg) at,
                    value = in(reg) value,
                    in("x8") release.number,
                    inlateout("x0") release.arguments[0] => result,
                    in("x1") release.arguments[1],
                    in("x2") release.arguments[2],
                    options(nostack),
                );
            }
            result
        }
    };
}
#[cfg(target_arch = "aarch64")]
cut!(takeover_cut_word, u32, "str {value:w}, [{at}]");
#[cfg(target_arch = "aarch64")]
cut!(takeover_cut_pair, u64, "str {value:x}, [{at}]");

/// The host form, for the run on ordinary memory.
#[cfg(target_arch = "x86_64")]
macro_rules! cut {
    ($name:ident, $type:ty, $store:literal) => {
        /// # Safety
        /// As the aarch64 form.
        #[inline(never)]
        pub unsafe extern "C" fn $name(
            at: *mut $type,
            value: $type,
            stamp: *mut u64,
            release: &Release,
        ) -> isize {
            let result: isize;
            unsafe {
                stamp.write_volatile(ticks());
                core::arch::asm!(
                    $store,
                    "syscall",
                    at = in(reg) at,
                    value = in(reg) value,
                    inlateout("rax") release.number => result,
                    in("rdi") release.arguments[0],
                    in("rsi") release.arguments[1],
                    in("rdx") release.arguments[2],
                    out("rcx") _,
                    out("r11") _,
                    options(nostack),
                );
            }
            result
        }
    };
}
#[cfg(target_arch = "x86_64")]
cut!(takeover_cut_word, u32, "mov dword ptr [{at}], {value:e}");
#[cfg(target_arch = "x86_64")]
cut!(takeover_cut_pair, u64, "mov qword ptr [{at}], {value:r}");

/// The release without a store, where a control leaves the last store to H.
pub fn release(release: &Release) -> isize {
    let [a, b, c] = release.arguments;
    let result = unsafe { libc::syscall(release.number as libc::c_long, a, b, c) };
    if result == -1 { -1 } else { result as isize }
}
