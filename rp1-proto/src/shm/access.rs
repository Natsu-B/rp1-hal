//! Volatile word access to a mapping and copies between a mapping and ordinary memory.
//!
//! A mapping may be I/O memory outside every Rust allocation, where `add` is undefined even
//! when the address is valid. Offsets into it use `wrapping_add`; callers check them against
//! the region length.
use crate::Message;
use core::{
    mem::{MaybeUninit, size_of},
    ptr,
};

#[cfg(feature = "store-spy")]
extern crate std;
#[cfg(feature = "store-spy")]
std::thread_local! {
    static STORES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// Take the number of raw mapping stores on this test thread.
#[cfg(feature = "store-spy")]
pub fn take_store_count() -> usize {
    STORES.replace(0)
}

#[inline(always)]
pub(super) unsafe fn ld(base: *const u8, offset: usize) -> u32 {
    #[cfg(test)]
    {
        super::tests::model::before_load(base.wrapping_add(offset));
        if let Some(value) = super::tests::bus::load(base.wrapping_add(offset), 4) {
            return value as u32;
        }
    }
    unsafe { ptr::read_volatile(base.wrapping_add(offset).cast()) }
}
#[inline(always)]
pub(super) unsafe fn st(base: *mut u8, offset: usize, value: u32) {
    #[cfg(test)]
    if super::tests::bus::store(base.wrapping_add(offset), 4, value.into()) {
        return;
    }
    #[cfg(feature = "store-spy")]
    STORES.set(STORES.get() + 1);
    unsafe { ptr::write_volatile(base.wrapping_add(offset).cast(), value) }
}
#[cfg(target_pointer_width = "64")]
#[inline(always)]
unsafe fn ld64(base: *const u8, offset: usize) -> u64 {
    #[cfg(test)]
    if let Some(value) = super::tests::bus::load(base.wrapping_add(offset), 8) {
        return value;
    }
    unsafe { ptr::read_volatile(base.wrapping_add(offset).cast()) }
}
#[cfg(target_pointer_width = "64")]
#[inline(always)]
unsafe fn st64(base: *mut u8, offset: usize, value: u64) {
    #[cfg(test)]
    if super::tests::bus::store(base.wrapping_add(offset), 8, value) {
        return;
    }
    #[cfg(feature = "store-spy")]
    STORES.set(STORES.get() + 1);
    unsafe { ptr::write_volatile(base.wrapping_add(offset).cast(), value) }
}

/// Copy `bytes` bytes (padded up to 4/8) from a mapping into ordinary memory.
///
/// # Safety
/// `src` is 8-byte aligned (4 on 32-bit targets) and readable for `bytes` rounded up to 8.
/// `dst` is writable ordinary memory for `bytes`.
#[inline(always)]
pub unsafe fn copy_from_mapping(dst: *mut u8, src: *const u8, bytes: usize) {
    #[cfg(test)]
    if super::tests::bus::is_32_bit() {
        return unsafe { copy_from_mapping_32(dst, src, bytes) };
    }
    #[cfg(target_pointer_width = "64")]
    {
        let mut i = 0;
        while i < bytes {
            let w = unsafe { ld64(src, i) }.to_le_bytes();
            let n = if bytes - i < 8 { bytes - i } else { 8 };
            unsafe { ptr::copy_nonoverlapping(w.as_ptr(), dst.add(i), n) };
            i += 8;
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    unsafe {
        copy_from_mapping_32(dst, src, bytes)
    }
}
#[cfg(any(test, not(target_pointer_width = "64")))]
#[inline(always)]
unsafe fn copy_from_mapping_32(dst: *mut u8, src: *const u8, bytes: usize) {
    let mut i = 0;
    while i < bytes {
        let w = unsafe { ld(src, i) }.to_le_bytes();
        let n = if bytes - i < 4 { bytes - i } else { 4 };
        unsafe { ptr::copy_nonoverlapping(w.as_ptr(), dst.add(i), n) };
        i += 4;
    }
}
/// Copy `bytes` bytes into a mapping; the tail of the last word is zero-filled.
///
/// # Safety
/// As [`copy_from_mapping`] with the roles swapped; `dst` is writable up to `bytes` rounded to 8.
#[inline(always)]
pub unsafe fn copy_to_mapping(dst: *mut u8, src: *const u8, bytes: usize) {
    #[cfg(test)]
    if super::tests::bus::is_32_bit() {
        return unsafe { copy_to_mapping_32(dst, src, bytes) };
    }
    #[cfg(target_pointer_width = "64")]
    {
        let mut i = 0;
        while i < bytes {
            let mut w = [0u8; 8];
            let n = if bytes - i < 8 { bytes - i } else { 8 };
            unsafe { ptr::copy_nonoverlapping(src.add(i), w.as_mut_ptr(), n) };
            unsafe { st64(dst, i, u64::from_le_bytes(w)) };
            i += 8;
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    unsafe {
        copy_to_mapping_32(dst, src, bytes)
    }
}
#[cfg(any(test, not(target_pointer_width = "64")))]
#[inline(always)]
unsafe fn copy_to_mapping_32(dst: *mut u8, src: *const u8, bytes: usize) {
    let mut i = 0;
    while i < bytes {
        let mut w = [0u8; 4];
        let n = if bytes - i < 4 { bytes - i } else { 4 };
        unsafe { ptr::copy_nonoverlapping(src.add(i), w.as_mut_ptr(), n) };
        unsafe { st(dst, i, u32::from_le_bytes(w)) };
        i += 4;
    }
}
pub(super) unsafe fn read_value<T: Message>(src: *const u8) -> T {
    let mut v = MaybeUninit::<T>::uninit();
    unsafe {
        copy_from_mapping(v.as_mut_ptr().cast(), src, size_of::<T>());
        // Message: every bit pattern is valid and there is no padding.
        v.assume_init()
    }
}

pub(super) fn aligned(p: *const u8) -> bool {
    !p.is_null() && p as usize & 7 == 0
}
