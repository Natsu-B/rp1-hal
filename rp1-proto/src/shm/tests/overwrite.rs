//! Overwrite-mode rings: lost-message accounting across index laps.
use super::mem;
use crate::shm::Error;
use crate::shm::access::{ld, st};
use crate::shm::*;
extern crate std;
use super::bus::{self, Bus};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;

#[test]
fn overwrite_pop_into_reports_lost() {
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    assert_eq!(tx.push_slice(&[0, 1, 2, 3, 4, 5]), 6);
    let mut out = [0u64; 8];
    assert_eq!(rx.pop_into(&mut out), Err(Error::Lost(2)));
    assert_eq!(rx.pop_into(&mut out), Ok(1));
    assert_eq!(out[0], 2);
}

#[test]
fn overwrite_ring_reports_lost_and_follows() {
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..10u64 {
        tx.push(&i).unwrap();
    }
    assert_eq!(rx.pop(), Err(Error::Lost(6)));
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [6, 7, 8, 9]);
    // With the ring full, a slot marked busy is being overwritten by the next lap (index 14,
    // `head` not yet past it): its message is lost.
    for i in 10..14u64 {
        tx.push(&i).unwrap();
    }
    unsafe { st(d, CONTROL_SIZE + (10 & 3) * 16 + 4, BUSY | 8) };
    assert_eq!(rx.pop(), Err(Error::Lost(1)));
    assert_eq!(rx.tail(), 11);
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [11, 12, 13]);
}

/// Attach a depth-4 `u64` ring, push `pushed`, and drain until `tail == drained`.
fn ring_at(d: *mut u8, c: *mut u8, pushed: u64, drained: u32) -> (RingTx<u64>, RingRx<u64>) {
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..pushed {
        tx.push(&i).unwrap();
    }
    while rx.tail() != drained {
        let _ = rx.pop();
    }
    (tx, rx)
}

/// Header of the slot for index `index` in a depth-4 `u64` ring.
fn header(index: u32) -> usize {
    CONTROL_SIZE + (index as usize & 3) * 16
}

/// A header the writer cannot produce stays an error, on every call, and the reader does not
/// move past it: a wrong length (also under `BUSY`), or a later lap or `BUSY` that `head`
/// shows cannot have started yet (a full ring is needed before the slot is taken again).
#[test]
fn overwrite_malformed_header_is_stable() {
    let cases = [
        (14, 10, BUSY | 9, Error::Corrupt),
        (14, 10, 9, Error::Corrupt),
        (14, 14, BUSY | 7, Error::Corrupt),
        (11, 14, 8, Error::Corrupt),
        (11, 14, BUSY | 8, Error::Corrupt),
        (11, 10, BUSY | 8, Error::Corrupt),
        (14, 18, 8, Error::Corrupt),
    ];
    for (pushed, seq, word, error) in cases {
        let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
        let mut ctrl = mem::<CONTROL_SIZE>();
        let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
        let (_tx, mut rx) = ring_at(d, c, pushed, 10);
        unsafe {
            st(d, header(10), seq);
            st(d, header(10) + 4, word);
        }
        for _ in 0..3 {
            assert_eq!(
                rx.pop(),
                Err(error),
                "head {pushed} seq {seq} word {word:#x}"
            );
        }
        assert_eq!((rx.tail(), unsafe { ld(c, TAIL) }), (10, 10));
    }
}

/// Forwards every access to memory and runs `script` once, just before the load of `at`.
struct Script {
    at: usize,
    script: Option<std::boxed::Box<dyn FnOnce()>>,
}
impl Bus for Script {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        if addr == self.at
            && let Some(script) = self.script.take()
        {
            script();
        }
        unsafe {
            match size {
                4 => u64::from(core::ptr::read_volatile(addr as *const u32)),
                _ => core::ptr::read_volatile(addr as *const u64),
            }
        }
    }
    fn store(&mut self, addr: usize, size: usize, value: u64) {
        unsafe {
            match size {
                4 => core::ptr::write_volatile(addr as *mut u32, value as u32),
                _ => core::ptr::write_volatile(addr as *mut u64, value),
            }
        }
    }
    fn barrier(&mut self) {}
    fn is_32_bit(&self) -> bool {
        false
    }
}
fn scripted<R>(at: *const u8, script: impl FnOnce() + 'static, f: impl FnOnce() -> R) -> R {
    let bus = Rc::new(RefCell::new(Script {
        at: at as usize,
        script: Some(std::boxed::Box::new(script)),
    }));
    bus::run(&bus, f)
}
/// Store without the bus (the script runs while the bus is borrowed).
fn poke(base: *mut u8, offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile(base.wrapping_add(offset).cast::<u32>(), value) }
}

/// The header changes while the payload is copied. A wrong slot index or length is an error
/// and the reader stays; the next lap (`seq = tail + depth`, ring full) is a loss.
#[test]
fn overwrite_header_changed_during_copy() {
    let cases = [
        (11, 8, Err(Error::Corrupt), 10),
        (10, 9, Err(Error::Corrupt), 10),
        (10, BUSY | 9, Err(Error::Corrupt), 10),
        (14, BUSY | 8, Err(Error::Lost(1)), 11),
        (14, 8, Err(Error::Lost(1)), 11),
    ];
    for (seq, word, result, tail) in cases {
        let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
        let mut ctrl = mem::<CONTROL_SIZE>();
        let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
        let (_tx, mut rx) = ring_at(d, c, 14, 10);
        let at = d.wrapping_add(header(10) + 8);
        let got = scripted(
            at,
            move || {
                poke(d, header(10), seq);
                poke(d, header(10) + 4, word);
            },
            || rx.pop(),
        );
        assert_eq!(got, result, "seq {seq} word {word:#x}");
        assert_eq!(rx.tail(), tail, "seq {seq} word {word:#x}");
    }
}

/// The reader samples `head = 4` at `tail = 0` and is preempted before it reads the slot; the
/// writer meanwhile reaches `head = 0x8000_0001`, so slot 0 holds `seq = 0x8000_0000`. The
/// loss is counted from a fresh `head`, not from the slot's sequence word.
#[test]
fn overwrite_reader_preempted_between_head_and_slot() {
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    let (_tx, mut rx) = ring_at(d, c, 4, 0);
    let first = 0x7fff_fffd_u32;
    let got = scripted(
        d.wrapping_add(header(0)),
        move || {
            for index in first..=0x8000_0000 {
                poke(d, header(index), BUSY | 8);
                poke(d, header(index) + 8, index);
                poke(d, header(index) + 12, 0);
                poke(d, header(index), index);
                poke(d, header(index) + 4, 8);
            }
            poke(d, HEAD, 0x8000_0001);
        },
        || rx.pop(),
    );
    assert_eq!(got, Err(Error::Lost(first)));
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [0x7fff_fffd, 0x7fff_fffe, 0x7fff_ffff, 0x8000_0000]);
}

/// The writer overwrote the slot at `tail` (its `seq` is a later lap) and has not stored `head`
/// yet: the message is reported lost at once, and the count stays exact once `head` follows.
#[test]
fn overwrite_later_lap_before_head_is_lost_without_waiting() {
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..5u64 {
        tx.push(&i).unwrap();
    }
    // Hide the fifth push's `head`: the reader sees four messages, slot 0 holds index 4.
    unsafe { st(d, HEAD, 4) };
    assert_eq!(rx.pop(), Err(Error::Lost(1)));
    assert_eq!(rx.pop(), Ok(Some(1)));
    unsafe { st(d, HEAD, 5) };
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [2, 3, 4]);
}

/// A slot no writer can produce (an earlier lap, or an index of another slot) is `Corrupt` on
/// every call, at once, and the reader does not move past it.
#[test]
fn overwrite_foreign_slot_is_corrupt_without_spinning() {
    for (seq, word) in [(1, 8), (0u32.wrapping_sub(4), 8), (2, BUSY | 8), (5, 8)] {
        let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
        let mut ctrl = mem::<CONTROL_SIZE>();
        let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
        let mut tx =
            unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
        let mut rx =
            unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
        tx.push(&0).unwrap();
        unsafe {
            st(d, CONTROL_SIZE, seq);
            st(d, CONTROL_SIZE + 4, word);
        }
        for _ in 0..3 {
            assert_eq!(rx.pop(), Err(Error::Corrupt), "seq {seq:#x} word {word:#x}");
        }
        assert_eq!((rx.tail(), unsafe { ld(c, TAIL) }), (0, 0));
    }
}

#[test]
fn overwrite_stopped_reader_survives_full_index_lap() {
    // A reader stopped at tail=0 while the writer runs 2^32 pushes.
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    unsafe { st(d, HEAD, u32::MAX - 3) };
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..4u64 {
        tx.push(&i).unwrap();
    }
    assert_eq!(unsafe { (ld(d, HEAD), ld(d, HEAD_HI)) }, (0, 1));
    assert_eq!(rx.available(), u32::MAX);
    assert_eq!(rx.pop(), Err(Error::Lost(u32::MAX - 3)));
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [0, 1, 2, 3]);
    assert_eq!(unsafe { (ld(c, TAIL), ld(c, TAIL_HI)) }, (0, 1));
    // The reader's lap survives a restart through the shared `tail_hi`.
    tx.push(&4).unwrap();
    let mut again =
        unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    assert_eq!(again.pop(), Ok(Some(4)));
    assert_eq!(again.pop(), Ok(None));
}

#[test]
fn overwrite_lost_beyond_u32_is_reported_in_parts() {
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    unsafe { st(d, HEAD, u32::MAX - 3) };
    unsafe { st(d, HEAD_HI, 1) };
    let mut tx = unsafe { RingTx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..4u64 {
        tx.push(&i).unwrap();
    }
    // 2^33 pushed, depth 4 kept: 2^33 - 4 lost in total.
    let mut lost = 0u64;
    loop {
        match rx.pop() {
            Err(Error::Lost(n)) => lost += u64::from(n),
            Ok(Some(v)) => {
                assert_eq!(v, 0);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(lost, (1u64 << 33) - 4);
}

#[test]
fn overwrite_torn_head_reads_as_empty() {
    // `head` wrapped but `head_hi` not yet visible: the reader must not see 2^32 lost.
    let mut data = mem::<{ CONTROL_SIZE + 4 * 16 }>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    unsafe {
        st(c, TAIL, u32::MAX);
        st(d, HEAD, 0);
    }
    let mut rx = unsafe { RingRx::<u64>::attach(d, 192, c, 128, 4, Overflow::Overwrite) }.unwrap();
    assert_eq!(rx.pop(), Ok(None));
    assert_eq!(rx.available(), 0);
}
