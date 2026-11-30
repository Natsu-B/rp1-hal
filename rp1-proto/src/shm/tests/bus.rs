//! A thread-local stand-in for the mapping: while one is installed, the accesses of
//! `shm::access` and `barrier()` go to it instead of to memory.
extern crate std;
use std::cell::RefCell;
use std::rc::Rc;

pub trait Bus {
    fn load(&mut self, addr: usize, size: usize) -> u64;
    fn store(&mut self, addr: usize, size: usize, value: u64);
    fn barrier(&mut self);
    /// Copy in 32-bit words, as RP1 does.
    fn is_32_bit(&self) -> bool;
}

std::thread_local!(static BUS: RefCell<Option<Rc<RefCell<dyn Bus>>>> = const { RefCell::new(None) });

/// Run `f` with `bus` in place of the mapping.
pub fn run<R>(bus: &Rc<RefCell<impl Bus + 'static>>, f: impl FnOnce() -> R) -> R {
    struct Remove;
    impl Drop for Remove {
        fn drop(&mut self) {
            BUS.with(|b| *b.borrow_mut() = None);
        }
    }
    let _remove = Remove;
    BUS.with(|b| *b.borrow_mut() = Some(bus.clone()));
    f()
}
fn installed() -> Option<Rc<RefCell<dyn Bus>>> {
    BUS.with(|b| b.borrow().clone())
}

pub fn load(addr: *const u8, size: usize) -> Option<u64> {
    installed().map(|bus| bus.borrow_mut().load(addr as usize, size))
}
pub fn store(addr: *mut u8, size: usize, value: u64) -> bool {
    installed()
        .map(|bus| bus.borrow_mut().store(addr as usize, size, value))
        .is_some()
}
pub fn barrier() {
    if let Some(bus) = installed() {
        bus.borrow_mut().barrier();
    }
}
pub fn is_32_bit() -> bool {
    installed().is_some_and(|bus| bus.borrow().is_32_bit())
}
