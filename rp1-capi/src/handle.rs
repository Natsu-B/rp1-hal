//! Handles: a boxed object that only the thread that created it may touch.
use crate::error::{Failure, RP1_E_INVALID, RP1_E_WRONG_THREAD};
use std::thread::{self, ThreadId};

/// An opaque C type and the Rust object its pointers stand for.
pub(crate) trait Handle {
    type Object;
}

pub(crate) struct Owned<T> {
    owner: ThreadId,
    object: T,
}

/// A handle on `object` for the calling thread. [`close`] frees it.
pub(crate) fn create<H: Handle>(object: H::Object) -> *mut H {
    let owner = thread::current().id();
    Box::into_raw(Box::new(Owned { owner, object })).cast()
}

/// Refuse a null handle and a handle of another thread.
///
/// # Safety
/// `handle` is null or an open handle from [`create`].
unsafe fn owned<H: Handle>(handle: *mut H) -> Result<*mut Owned<H::Object>, Failure> {
    let owned = handle.cast::<Owned<H::Object>>();
    if owned.is_null() {
        return Err(Failure::new(RP1_E_INVALID, "the handle is NULL"));
    }
    // SAFETY: the handle is open. `owner` never changes, and this reads it without a reference
    // to the object, which its own thread may be using.
    if unsafe { (*owned).owner } != thread::current().id() {
        return Err(Failure::new(
            RP1_E_WRONG_THREAD,
            "the handle belongs to the thread that opened the connection",
        ));
    }
    Ok(owned)
}

/// Run `f` on the object of `handle`.
///
/// # Safety
/// As for [`owned`]; `f` does not use `handle`.
pub(crate) unsafe fn with<H: Handle, R>(
    handle: *mut H,
    f: impl FnOnce(&mut H::Object) -> Result<R, Failure>,
) -> Result<R, Failure> {
    // SAFETY: this is the only thread that reaches the object, and no call runs inside another.
    unsafe { f(&mut (*owned(handle)?).object) }
}

/// Drop the object of `handle` and free the handle. Null succeeds; a failure frees nothing.
///
/// # Safety
/// As for [`owned`].
pub(crate) unsafe fn close<H: Handle>(handle: *mut H) -> Result<(), Failure> {
    if !handle.is_null() {
        // SAFETY: the pointer came from `create`, and the caller gives up the handle.
        drop(unsafe { Box::from_raw(owned(handle)?) });
    }
    Ok(())
}

/// A handle of the calling thread whose object is uninitialized, for calls that must fail before
/// they reach the object.
#[cfg(test)]
pub(crate) fn hollow<H: Handle>() -> Box<std::mem::MaybeUninit<Owned<H::Object>>> {
    let mut handle = Box::new_uninit();
    let owned: *mut Owned<H::Object> = handle.as_mut_ptr();
    // SAFETY: in bounds of the allocation; writes one field without a reference.
    unsafe { (&raw mut (*owned).owner).write(thread::current().id()) };
    handle
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Counter;
    impl Handle for Counter {
        type Object = Rc<Cell<u32>>;
    }

    #[test]
    fn only_the_owner_uses_and_closes_a_handle() {
        let count = Rc::new(Cell::new(0));
        let handle = create::<Counter>(count.clone());
        let address = handle as usize;
        thread::spawn(move || {
            let handle = address as *mut Counter;
            let used = unsafe { with(handle, |_| -> Result<(), _> { panic!("ran") }) };
            assert_eq!(used.unwrap_err().code, RP1_E_WRONG_THREAD);
            assert_eq!(
                unsafe { close(handle) }.unwrap_err().code,
                RP1_E_WRONG_THREAD
            );
        })
        .join()
        .unwrap();
        let used = unsafe { with(handle, |count| Ok(count.replace(1))) };
        assert_eq!(used.unwrap(), 0);
        assert_eq!((count.get(), Rc::strong_count(&count)), (1, 2));
        unsafe { close(handle) }.unwrap();
        assert_eq!(Rc::strong_count(&count), 1);
    }

    #[test]
    fn null_closes_but_cannot_be_used() {
        let null = std::ptr::null_mut::<Counter>();
        unsafe { close(null) }.unwrap();
        let used = unsafe { with(null, |_| Ok(())) };
        assert_eq!(used.unwrap_err().code, RP1_E_INVALID);
    }
}
