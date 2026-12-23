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
    // `tail` matches `head` in the low word only: the reader is a full lap behind.
    assert!(!tx.all_consumed());
    assert_eq!(rx.available(), u32::MAX);
    assert_eq!(rx.pop(), Err(Error::Lost(u32::MAX - 3)));
    let got: vec::Vec<_> = core::iter::from_fn(|| rx.pop().unwrap()).collect();
    assert_eq!(got, [0, 1, 2, 3]);
    assert_eq!(unsafe { (ld(c, TAIL), ld(c, TAIL_HI)) }, (0, 1));
    assert!(tx.all_consumed());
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

/// Records the stores of a writer instead of performing them; loads read memory.
struct Recorder {
    base: usize,
    stores: vec::Vec<(usize, usize, u64)>,
    is_32_bit: bool,
}
impl Bus for Recorder {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        unsafe { raw_load(addr, size) }
    }
    fn store(&mut self, addr: usize, size: usize, value: u64) {
        self.stores.push((addr - self.base, size, value));
    }
    fn barrier(&mut self) {}
    fn is_32_bit(&self) -> bool {
        self.is_32_bit
    }
}

/// Applies the first `cut[j]` of `stores` (in order) just before the reader's `j`th load.
struct Interleave {
    base: usize,
    stores: vec::Vec<(usize, usize, u64)>,
    cut: vec::Vec<usize>,
    loads: usize,
    done: usize,
    is_32_bit: bool,
}
impl Interleave {
    fn apply(&mut self, upto: usize) {
        while self.done < upto.min(self.stores.len()) {
            let (offset, size, value) = self.stores[self.done];
            unsafe { raw_store(self.base + offset, size, value) };
            self.done += 1;
        }
    }
}
impl Bus for Interleave {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        let upto = self.cut.get(self.loads).copied().unwrap_or(self.done);
        self.apply(upto);
        self.loads += 1;
        unsafe { raw_load(addr, size) }
    }
    fn store(&mut self, addr: usize, size: usize, value: u64) {
        unsafe { raw_store(addr, size, value) }
    }
    fn barrier(&mut self) {}
    fn is_32_bit(&self) -> bool {
        self.is_32_bit
    }
}
unsafe fn raw_load(addr: usize, size: usize) -> u64 {
    unsafe {
        match size {
            4 => u64::from(core::ptr::read_volatile(addr as *const u32)),
            _ => core::ptr::read_volatile(addr as *const u64),
        }
    }
}
unsafe fn raw_store(addr: usize, size: usize, value: u64) {
    unsafe {
        match size {
            4 => core::ptr::write_volatile(addr as *mut u32, value as u32),
            _ => core::ptr::write_volatile(addr as *mut u64, value),
        }
    }
}

type Pair = [u64; 2];
const PAIR_SLOT: usize = 8 + 16;
const PAIR_LEN: usize = CONTROL_SIZE + 4 * PAIR_SLOT;

/// A full depth-4 ring of `Pair`s (`[i, i + 100]` for index `i`) with `head = 14`, `tail = 10`:
/// the next push (index 14) takes the slot of index 10.
fn full_pair_ring(d: *mut u8, c: *mut u8) -> (RingTx<Pair>, RingRx<Pair>) {
    let mut tx =
        unsafe { RingTx::<Pair>::attach(d, PAIR_LEN, c, 128, 4, Overflow::Overwrite) }.unwrap();
    let mut rx =
        unsafe { RingRx::<Pair>::attach(d, PAIR_LEN, c, 128, 4, Overflow::Overwrite) }.unwrap();
    for i in 0..14u64 {
        tx.push(&[i, i + 100]).unwrap();
    }
    while rx.tail() != 10 {
        let _ = rx.pop();
    }
    (tx, rx)
}

/// Every split `cut` of `stores` over `loads` loads, as the non-decreasing counts of stores
/// done before each load.
fn every_cut(
    stores: usize,
    loads: usize,
    cut: &mut vec::Vec<usize>,
    each: &mut dyn FnMut(&[usize]),
) {
    if cut.len() == loads {
        return each(cut);
    }
    let from = cut.last().copied().unwrap_or(0);
    for n in from..=stores {
        cut.push(n);
        every_cut(stores, loads, cut, each);
        cut.pop();
    }
}

/// The writer laps a reader that is reading the oldest slot of a full overwrite ring: every
/// interleaving of the writer's stores for index 14 (as `push` makes them, in its order) with
/// the loads of one `pop` at `tail = 10`. The reader returns message 10 whole or reports it
/// lost; it never returns a payload that mixes two messages, and never `Corrupt`. Both copy
/// widths, for each side.
#[test]
fn overwrite_pop_never_returns_a_torn_payload() {
    for writer_32_bit in [false, true] {
        for reader_32_bit in [false, true] {
            let mut data = mem::<PAIR_LEN>();
            let mut ctrl = mem::<CONTROL_SIZE>();
            let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
            let (mut tx, _) = full_pair_ring(d, c);
            let (data0, ctrl0) = (data.0, ctrl.0);
            let recorder = Rc::new(RefCell::new(Recorder {
                base: d as usize,
                stores: vec::Vec::new(),
                is_32_bit: writer_32_bit,
            }));
            bus::run(&recorder, || tx.push(&[14, 114])).unwrap();
            let stores = recorder.borrow().stores.clone();
            // Each run starts from the same memory; the reader resumes at the shared `tail`.
            let mut pop = |cut: vec::Vec<usize>| {
                data.0 = data0;
                ctrl.0 = ctrl0;
                let mut rx =
                    unsafe { RingRx::<Pair>::attach(d, PAIR_LEN, c, 128, 4, Overflow::Overwrite) }
                        .unwrap();
                let bus = Rc::new(RefCell::new(Interleave {
                    base: d as usize,
                    stores: stores.clone(),
                    cut,
                    loads: 0,
                    done: 0,
                    is_32_bit: reader_32_bit,
                }));
                let got = bus::run(&bus, || rx.pop());
                let loads = bus.borrow().loads;
                (got, rx.tail(), loads)
            };
            // The loads of an undisturbed pop.
            let (got, _, loads) = pop(vec::Vec::new());
            assert_eq!(got, Ok(Some([10, 110])));
            let mut runs = 0;
            every_cut(stores.len(), loads, &mut vec::Vec::new(), &mut |cut| {
                let (got, tail, _) = pop(cut.to_vec());
                let whole = got == Ok(Some([10, 110]));
                let lost = got == Err(Error::Lost(1)) && tail == 11;
                assert!(
                    whole || lost,
                    "{got:?} tail {tail}: writer 32-bit {writer_32_bit}, reader 32-bit \
                     {reader_32_bit}, stores done before each load {cut:?}"
                );
                runs += 1;
            });
            assert!(runs > 1000, "{runs}");
        }
    }
}

const WRAP_LEN: usize = CONTROL_SIZE + 2 * 16;

/// A depth-two ring whose writer stores `head`, then `head_hi`, on the 2^32 index wrap, read by
/// a reader stopped a full lap behind (logical tail 0, `head` at `2^32 - 1`): every interleaving
/// of the writer's next two pushes (indices `2^32 - 1` and `2^32`) with one `pop`'s loads. A
/// `head_hi` sampled before the wrap and a `head` sampled after both pushes give a distance of
/// one, and the slot of index `2^32` carries the low sequence number 0 of index 0. The pop
/// never returns that message as index 0, and draining the ring afterwards delivers each
/// message once, with every index accounted for.
#[test]
fn overwrite_pop_across_the_head_wrap_returns_no_later_lap() {
    let mut data = mem::<WRAP_LEN>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    unsafe { st(d, HEAD, u32::MAX - 1) };
    let mut tx =
        unsafe { RingTx::<u64>::attach(d, WRAP_LEN, c, 128, 2, Overflow::Overwrite) }.unwrap();
    // Index 2^32 - 2.
    tx.push(&1).unwrap();
    let (data0, ctrl0) = (data.0, ctrl.0);
    let recorder = Rc::new(RefCell::new(Recorder {
        base: d as usize,
        stores: vec::Vec::new(),
        is_32_bit: false,
    }));
    bus::run(&recorder, || {
        tx.push(&2).unwrap();
        tx.push(&3).unwrap();
    });
    let stores = recorder.borrow().stores.clone();
    let mut pop = |cut: vec::Vec<usize>| {
        data.0 = data0;
        ctrl.0 = ctrl0;
        let mut rx =
            unsafe { RingRx::<u64>::attach(d, WRAP_LEN, c, 128, 2, Overflow::Overwrite) }.unwrap();
        let bus = Rc::new(RefCell::new(Interleave {
            base: d as usize,
            stores: stores.clone(),
            cut,
            loads: 0,
            done: 0,
            is_32_bit: false,
        }));
        let first = bus::run(&bus, || rx.pop());
        let loads = bus.borrow().loads;
        // The writer finishes; the reader drains.
        bus.borrow_mut().apply(stores.len());
        let (mut lost, mut delivered) = (0u64, vec::Vec::new());
        let mut take = |got| match got {
            Ok(Some(value)) => delivered.push(value),
            Err(Error::Lost(n)) => lost += u64::from(n),
            Ok(None) => {}
            other => panic!("{other:?}"),
        };
        take(first);
        loop {
            match rx.pop() {
                Ok(None) => break,
                got => take(got),
            }
        }
        (first, lost, delivered, loads)
    };
    // An undisturbed `pop` loads the head (three words), the slot header (two) and the head
    // again in `reconcile` (three). A head sample that sees `head_hi` change is taken once more
    // (three more), in either place: the longest `pop` makes fourteen loads. Every cut covers
    // all of them, so the writer can also move during the longer paths.
    const MAX_LOADS: usize = 3 + 3 + 2 + 3 + 3;
    let (_, _, _, undisturbed) = pop(vec::Vec::new());
    assert_eq!(undisturbed, 8);
    let (mut runs, mut longer) = (0, 0);
    every_cut(stores.len(), MAX_LOADS, &mut vec::Vec::new(), &mut |cut| {
        let (first, lost, delivered, loads) = pop(cut.to_vec());
        assert!(
            loads <= MAX_LOADS,
            "{loads} loads: stores done before each load {cut:?}"
        );
        longer += usize::from(loads > undisturbed);
        assert!(
            !matches!(first, Ok(Some(_))),
            "{first:?}: stores done before each load {cut:?}"
        );
        assert_eq!(delivered, [2, 3], "stores done before each load {cut:?}");
        assert_eq!(lost, (1 << 32) - 1, "stores done before each load {cut:?}");
        runs += 1;
    });
    assert!(runs > 100, "{runs}");
    assert!(longer > 0, "no run took a longer path");
}

// One real push interleaved with every load of pop, including the second head
// sample. Start two messages before the specified head to seed both slots.
fn lagged_pop(head: u64, tail: u32) {
    let mut data = mem::<WRAP_LEN>();
    let mut ctrl = mem::<CONTROL_SIZE>();
    let (d, c) = (data.0.as_mut_ptr(), ctrl.0.as_mut_ptr());
    unsafe {
        st(d, HEAD, (head - 2) as u32);
        st(d, HEAD_HI, ((head - 2) >> 32) as u32);
        st(c, TAIL, tail);
    }
    let mut tx =
        unsafe { RingTx::<u64>::attach(d, WRAP_LEN, c, CONTROL_SIZE, 2, Overflow::Overwrite) }
            .unwrap();
    tx.push(&(head - 2)).unwrap();
    tx.push(&(head - 1)).unwrap();
    let (data0, ctrl0) = (data.0, ctrl.0);
    let recorder = Rc::new(RefCell::new(Recorder {
        base: d as usize,
        stores: vec::Vec::new(),
        is_32_bit: false,
    }));
    bus::run(&recorder, || tx.push(&head)).unwrap();
    let stores = recorder.borrow().stores.clone();
    every_cut(stores.len(), 14, &mut vec::Vec::new(), &mut |cut| {
        data.0 = data0;
        ctrl.0 = ctrl0;
        let mut rx =
            unsafe { RingRx::<u64>::attach(d, WRAP_LEN, c, CONTROL_SIZE, 2, Overflow::Overwrite) }
                .unwrap();
        let bus = Rc::new(RefCell::new(Interleave {
            base: d as usize,
            stores: stores.clone(),
            cut: cut.to_vec(),
            loads: 0,
            done: 0,
            is_32_bit: false,
        }));
        let first = bus::run(&bus, || rx.pop());
        assert!(bus.borrow().loads <= cut.len());
        bus.borrow_mut().apply(stores.len());
        let mut lost = match first {
            Err(Error::Lost(n)) => u64::from(n),
            Ok(None) if head as u32 == u32::MAX => 0, // torn head behind tail
            other => panic!("unexpected first pop {other:?} at {cut:?}"),
        };
        // Reattach at the saved tail and count even losses split over several calls.
        let mut rx =
            unsafe { RingRx::<u64>::attach(d, WRAP_LEN, c, CONTROL_SIZE, 2, Overflow::Overwrite) }
                .unwrap();
        loop {
            match rx.pop() {
                Err(Error::Lost(n)) => lost += u64::from(n),
                got => {
                    assert_eq!(got, Ok(Some(head - 1)));
                    break;
                }
            }
        }
        assert_eq!(lost, head - 1 - u64::from(tail));
        assert_eq!(rx.pop(), Ok(Some(head)));
        assert_eq!(rx.pop(), Ok(None));
    });
}

#[test]
fn overwrite_lag_stays_just_below_one_lap_through_a_wrap() {
    lagged_pop((1 << 32) - 1, 1);
}

#[test]
fn late_overwrite_reader_catches_up_without_a_wrap_during_pop() {
    for laps in 1..=3 {
        lagged_pop((laps << 32) + 5, 0);
    }
}
