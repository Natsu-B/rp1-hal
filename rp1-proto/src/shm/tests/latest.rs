//! `latest`: layout, the order of the accesses, and what a reader may accept.
use super::bus::{self, Bus};
use crate::Message;
use crate::shm::Error;
use crate::shm::latest::*;
use core::num::NonZeroU64;
use core::time::Duration;
extern crate std;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const SEQ: usize = 0;

/// A zeroed region and its length.
fn region(elem: usize) -> (Vec<u64>, usize) {
    let len = latest_size(elem);
    (vec![0; len.div_ceil(8)], len)
}
fn bytes(memory: &[u64]) -> Vec<u8> {
    memory.iter().flat_map(|w| w.to_le_bytes()).collect()
}
fn stamp(n: u32) -> Option<NonZeroU64> {
    NonZeroU64::new(u64::from(n) << 32 | u64::from(n))
}
fn attach<T: Message>(memory: &mut [u64], len: usize) -> (LatestTx<T>, LatestRx<T>) {
    let base = memory.as_mut_ptr().cast::<u8>();
    unsafe {
        (
            LatestTx::attach(base, len, 2).unwrap(),
            LatestRx::attach(base, len, || 0).unwrap(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Load {
        offset: usize,
        size: usize,
    },
    Store {
        offset: usize,
        size: usize,
        value: u64,
    },
    Barrier,
}
use Event::{Barrier, Load, Store};

/// Plain memory that records the accesses.
struct Recorder {
    memory: Vec<u8>,
    base: usize,
    is_32_bit: bool,
    events: Vec<Event>,
}
impl Recorder {
    fn new(memory: &[u64], is_32_bit: bool) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            memory: bytes(memory),
            base: memory.as_ptr() as usize,
            is_32_bit,
            events: Vec::new(),
        }))
    }
    fn take(recorder: &Rc<RefCell<Self>>) -> Vec<Event> {
        core::mem::take(&mut recorder.borrow_mut().events)
    }
}
fn load_le(memory: &[u8], offset: usize, size: usize) -> u64 {
    let mut word = [0; 8];
    word[..size].copy_from_slice(&memory[offset..offset + size]);
    u64::from_le_bytes(word)
}
fn store_le(memory: &mut [u8], offset: usize, size: usize, value: u64) {
    memory[offset..offset + size].copy_from_slice(&value.to_le_bytes()[..size]);
}
impl Bus for Recorder {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        let offset = addr - self.base;
        self.events.push(Load { offset, size });
        load_le(&self.memory, offset, size)
    }
    fn store(&mut self, addr: usize, size: usize, value: u64) {
        let offset = addr - self.base;
        self.events.push(Store {
            offset,
            size,
            value,
        });
        store_le(&mut self.memory, offset, size, value);
    }
    fn barrier(&mut self) {
        self.events.push(Barrier);
    }
    fn is_32_bit(&self) -> bool {
        self.is_32_bit
    }
}

#[test]
fn layout_is_aligned_for_every_size() {
    // The bytes of protocol.md §5.1.
    assert_eq!((latest_stride(4), latest_size(4)), (24, 64));
    for elem in 1..=LATEST_MAX {
        let stride = latest_stride(elem);
        assert_eq!(stride % 8, 0, "{elem}");
        assert!((16 + elem..16 + elem + 8).contains(&stride), "{elem}");
        assert_eq!(latest_size(elem), 16 + 2 * stride);
    }
}

#[test]
fn attach_checks_the_region() {
    let (mut memory, len) = region(4);
    let base = memory.as_mut_ptr().cast::<u8>();
    let check = |base, len| unsafe {
        let tx = LatestTx::<u32>::attach(base, len, 2).err();
        assert_eq!(LatestRx::<u32>::attach(base, len, || 0).err(), tx);
        tx
    };
    assert_eq!(check(base, len), None);
    assert_eq!(check(base, len - 1), Some(Error::Layout));
    assert_eq!(check(unsafe { base.add(4) }, len), Some(Error::Layout));
    assert_eq!(check(core::ptr::null_mut(), len), Some(Error::Layout));
    let empty = unsafe { LatestTx::<[u8; 0]>::attach(base, len, 2) };
    assert_eq!(empty.err(), Some(Error::Layout));
    let (mut memory, len) = region(LATEST_MAX + 1);
    let base = memory.as_mut_ptr().cast::<u8>();
    let large = unsafe { LatestTx::<[u8; LATEST_MAX + 1]>::attach(base, len, 2) };
    assert_eq!(large.err(), Some(Error::Layout));
}

/// Publishes and reads twice; every access is aligned and stays in its own face.
fn check_accesses<T: Message + PartialEq + core::fmt::Debug>(values: [T; 2], is_32_bit: bool) {
    let elem = size_of::<T>();
    let (mut memory, len) = region(elem);
    let (mut tx, mut rx) = attach::<T>(&mut memory, len);
    let recorder = Recorder::new(&memory, is_32_bit);
    bus::run(&recorder, || {
        for (seq, value) in (1..).zip(values) {
            let face = 16 + (seq & 1) * latest_stride(elem);
            let face = face..face + latest_stride(elem);
            tx.write(&value, stamp(7), 3);
            let stores = Recorder::take(&recorder);
            let snapshot = rx.read(|| 0).unwrap().unwrap();
            assert_eq!((snapshot.value, snapshot.stamp), (value, stamp(7)));
            assert_eq!((snapshot.generation, snapshot.arm), (2, 3));
            for event in stores.into_iter().chain(Recorder::take(&recorder)) {
                let (Load { offset, size } | Store { offset, size, .. }) = event else {
                    continue;
                };
                assert_eq!(offset % size, 0, "{elem}: {event:?}");
                assert!(
                    (offset, size) == (SEQ, 4)
                        || (face.start <= offset && offset + size <= face.end),
                    "{elem}: {event:?} outside {face:?}"
                );
            }
        }
    });
}

#[test]
fn accesses_are_aligned_and_stay_in_one_face() {
    macro_rules! sizes {
        ($($n:literal)*) => {$(
            check_accesses([[1u8; $n], [2; $n]], false);
            check_accesses([[1u8; $n], [2; $n]], true);
        )*};
    }
    sizes!(1 2 3 4 5 6 7 8 9 11 12 13 15 16 17 20 23 24 63 255 1023 1024);
    for is_32_bit in [false, true] {
        check_accesses([1u8, 2], is_32_bit);
        check_accesses([1u16, 2], is_32_bit);
        check_accesses([1u32, 2], is_32_bit);
        check_accesses([1f64, 2.0], is_32_bit);
        check_accesses([[1u16; 3], [2; 3]], is_32_bit);
        check_accesses([[1u32; 3], [2; 3]], is_32_bit);
    }
}

#[test]
fn a_publication_needs_no_readback() {
    for is_32_bit in [false, true] {
        let (memory, len) = region(4);
        let recorder = Recorder::new(&memory, is_32_bit);
        bus::run(&recorder, || {
            let base = memory.as_ptr().cast_mut().cast();
            let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 2) }.unwrap();
            // The ownership transfer does: exactly the commit word, before any store.
            let load_seq = Load {
                offset: SEQ,
                size: 4,
            };
            assert_eq!(Recorder::take(&recorder), [load_seq]);
            tx.write(&5, None, 0);
            let events = Recorder::take(&recorder);
            assert!(!events.iter().any(|e| matches!(e, Load { .. })));
            // Face, barrier, commit, barrier.
            let commit = Store {
                offset: SEQ,
                size: 4,
                value: 1,
            };
            let n = events.len();
            assert_eq!(events[n - 3..], [Barrier, commit, Barrier]);
            assert!(events[..n - 3].iter().all(|e| matches!(e, Store { .. })));
        });
    }
}

/// An I/O window is no Rust allocation: its base has no provenance, and every access goes to
/// the bus. Under Miri, `add` on such a base is reported as undefined; `wrapping_add` is not.
#[test]
fn an_io_window_outside_rust_memory() {
    const WINDOW: usize = 0x4000_0000;
    for is_32_bit in [false, true] {
        let len = latest_size(12);
        let recorder = Rc::new(RefCell::new(Recorder {
            memory: vec![0; len],
            base: WINDOW,
            is_32_bit,
            events: Vec::new(),
        }));
        bus::run(&recorder, || {
            let base = core::ptr::without_provenance_mut::<u8>(WINDOW);
            let mut tx = unsafe { LatestTx::<[u32; 3]>::attach(base, len, 2) }.unwrap();
            let mut rx = unsafe { LatestRx::<[u32; 3]>::attach(base, len, || 0) }.unwrap();
            for n in 1..=3 {
                tx.write(&[n; 3], stamp(n), n);
                let snapshot = rx.read(|| 0).unwrap().unwrap();
                assert_eq!((snapshot.value, snapshot.arm), ([n; 3], n));
            }
        });
        let events = Recorder::take(&recorder);
        assert!(events.iter().all(|e| match *e {
            Load { offset, size } | Store { offset, size, .. } => offset + size <= len,
            Barrier => true,
        }));
    }
}

/// RP1 loads of one read. Over the outbound window each is a PCIe round trip.
#[test]
fn rp1_load_count() {
    fn loads<const N: usize>() -> usize {
        let (mut memory, len) = region(N);
        let (mut tx, mut rx) = attach::<[u8; N]>(&mut memory, len);
        let recorder = Recorder::new(&memory, true);
        bus::run(&recorder, || {
            tx.write(&[1; N], None, 0);
            Recorder::take(&recorder);
            rx.read(|| 0).unwrap().unwrap();
            let events = Recorder::take(&recorder);
            assert!(!events.iter().any(|e| matches!(e, Store { .. })));
            events.iter().filter(|e| matches!(e, Load { .. })).count()
        })
    }
    // Two of `seq`, four of the face header, one per word of the value.
    assert_eq!(loads::<1>(), 7);
    assert_eq!(loads::<4>(), 7);
    assert_eq!(loads::<64>(), 22);
    assert_eq!(loads::<256>(), 70);
    assert_eq!(loads::<1024>(), 262);
}

/// A store with the payload of publication `n`, so that a mix of two is visible.
fn value(n: u32) -> u32 {
    n ^ 0x5a5a_0000
}

/// `events` with every 64-bit store as the two 32-bit stores a 32-bit reader may see.
fn halves(events: &[Event]) -> Vec<Event> {
    let mut split = Vec::new();
    for &event in events {
        match event {
            Store {
                offset,
                size: 8,
                value,
            } => {
                for (offset, value) in [(offset, value & 0xffff_ffff), (offset + 4, value >> 32)] {
                    split.push(Store {
                        offset,
                        size: 4,
                        value,
                    });
                }
            }
            other => split.push(other),
        }
    }
    split
}

/// The memory after every prefix of a writer's stores. The stores between two barriers may
/// land in any order (`order` picks one); no store passes a barrier.
fn landings(
    mut memory: Vec<u8>,
    events: &[Event],
    order: &mut dyn FnMut(usize) -> usize,
) -> Vec<Vec<u8>> {
    let mut states = vec![memory.clone()];
    for epoch in events.split(|e| *e == Barrier) {
        let mut pending = epoch.to_vec();
        while !pending.is_empty() {
            let next = order(pending.len());
            let Store {
                offset,
                size,
                value,
            } = pending.remove(next)
            else {
                panic!("the writer loads");
            };
            store_le(&mut memory, offset, size, value);
            states.push(memory.clone());
        }
    }
    states
}

/// Depth-first search over every sequence of choices. Shared by the test and its bus.
#[derive(Clone, Default)]
struct Choices(Rc<RefCell<Vec<(usize, usize)>>>, Rc<Cell<usize>>);
impl Choices {
    /// One of `n` alternatives.
    fn choose(&self, n: usize) -> usize {
        let at = self.1.replace(self.1.get() + 1);
        let mut taken = self.0.borrow_mut();
        if at == taken.len() {
            taken.push((0, n));
        }
        taken[at].0
    }
    /// Start over with the next sequence; `false` after the last one.
    fn next(&self) -> bool {
        self.1.set(0);
        let mut taken = self.0.borrow_mut();
        while let Some((choice, n)) = taken.pop() {
            if choice + 1 < n {
                taken.push((choice + 1, n));
                return true;
            }
        }
        false
    }
}

/// A reader of `states`. Every load happens at some point of the writer's progress, not
/// before a load that is separated from it by a barrier; `choose` picks it.
struct Reader {
    states: Vec<Vec<u8>>,
    base: usize,
    is_32_bit: bool,
    choices: Choices,
    /// No later load happens before this state.
    floor: usize,
    /// The latest state seen since the barrier.
    latest: usize,
    /// The last value of `seq` the reader loaded.
    seq: u32,
}
impl Bus for Reader {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        let offset = addr - self.base;
        let word = |state: &Vec<u8>| load_le(state, offset, size);
        // Only the points where the word changes matter; the earliest of them leaves the
        // later loads the most freedom.
        let points: Vec<usize> = (self.floor..self.states.len())
            .filter(|&i| i == self.floor || word(&self.states[i]) != word(&self.states[i - 1]))
            .collect();
        let at = points[self.choices.choose(points.len())];
        self.latest = self.latest.max(at);
        let value = word(&self.states[at]);
        if offset == SEQ {
            self.seq = value as u32;
        }
        value
    }
    fn store(&mut self, _: usize, _: usize, _: u64) {
        panic!("the reader stores");
    }
    fn barrier(&mut self) {
        self.floor = self.latest;
    }
    fn is_32_bit(&self) -> bool {
        self.is_32_bit
    }
}

/// Every schedule of one read against two publications, with `first` and the one after it
/// already there. The stores between two barriers land in every order if `any_store_order`,
/// else as 32-bit halves, forwards or backwards.
fn every_schedule(first: u32, writer_32_bit: bool, reader_32_bit: bool, any_store_order: bool) {
    let mut sequences = vec![first];
    while sequences.len() < 4 {
        sequences.push(match sequences[sequences.len() - 1] {
            0xffff_fffe => 1,
            n => n + 1,
        });
    }
    let (mut memory, len) = region(4);
    memory[0] = u64::from(first - 1);
    let base = memory.as_mut_ptr().cast::<u8>();
    let recorder = Recorder::new(&memory, writer_32_bit);
    let (initial, events) = bus::run(&recorder, || {
        let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 2) }.unwrap();
        let mut publish = |n: u32| tx.write(&value(n), stamp(n), n);
        publish(sequences[0]);
        publish(sequences[1]);
        let initial = recorder.borrow().memory.clone();
        Recorder::take(&recorder);
        publish(sequences[2]);
        publish(sequences[3]);
        (initial, Recorder::take(&recorder))
    });

    let mut accepted = Vec::new();
    let mut refused = 0;
    let choices = Choices::default();
    loop {
        let states = if any_store_order {
            landings(initial.clone(), &events, &mut |n| choices.choose(n))
        } else {
            let backwards = choices.choose(2) == 1;
            let mut order = |n| if backwards { n - 1 } else { 0 };
            landings(initial.clone(), &halves(&events), &mut order)
        };
        let reader = Rc::new(RefCell::new(Reader {
            states,
            base: base as usize,
            is_32_bit: reader_32_bit,
            choices: choices.clone(),
            floor: 0,
            latest: 0,
            seq: 0,
        }));
        let mut rx = unsafe { LatestRx::<u32>::attach(base, len, || 0) }.unwrap();
        let result = bus::run(&reader, || rx.try_read(&mut || 0));
        let seq = reader.borrow().seq;
        match result {
            Ok(snapshot) => {
                let got = snapshot.unwrap();
                // All of it belongs to the sequence that was accepted.
                assert_eq!(got.value, value(seq), "torn or stale, seq {seq}");
                assert_eq!((got.stamp, got.arm), (stamp(seq), seq));
                assert_eq!(got.generation, 2);
                if !accepted.contains(&seq) {
                    accepted.push(seq);
                }
            }
            Err(error) => {
                assert_eq!(error, ReadError::Busy);
                refused += 1;
            }
        }
        if !choices.next() {
            break;
        }
    }
    // Not vacuous: each publication was read, and some reads were refused.
    accepted.sort_by_key(|s| sequences.iter().position(|n| n == s));
    assert_eq!(accepted, sequences[1..]);
    assert!(refused > 0);
}

#[test]
fn face_is_not_reused_before_the_next_commit() {
    // 64-bit words: every order of the stores between two barriers.
    every_schedule(1, false, false, true);
    // Word by word, with RP1 on neither side, either or both.
    every_schedule(1, false, false, false);
    every_schedule(1, false, true, false);
    every_schedule(1, true, false, false);
    every_schedule(1, true, true, false);
}

#[test]
fn faces_stay_exclusive_across_the_wrap() {
    for first in [0xffff_fffb, 0xffff_fffc, 0xffff_fffd] {
        every_schedule(first, false, false, true);
    }
}

#[test]
fn wrap_alternates_faces() {
    let (mut memory, len) = region(4);
    memory[0] = 0xffff_fffb;
    let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
    let expected = [0xffff_fffcu32, 0xffff_fffd, 0xffff_fffe, 1, 2, 3, 4, 5];
    for (n, seq) in (0..).zip(expected) {
        let before = bytes(&memory);
        tx.write(&n, None, 0);
        let after = bytes(&memory);
        assert_eq!(load_le(&after, SEQ, 4), u64::from(seq));
        // The face published before is untouched.
        let published = 16 + (1 - (seq as usize & 1)) * latest_stride(4);
        let published = published..published + latest_stride(4);
        assert_eq!(after[published.clone()], before[published]);
        assert_eq!(rx.read(|| 0).unwrap().unwrap().value, n);
    }
}

/// A writer that intervenes when the reader loads `seq` for the second time.
struct Intervening<F> {
    memory: Vec<u8>,
    base: usize,
    seq_loads: u32,
    intervene: F,
}
impl<F: FnMut(&mut [u8])> Bus for Intervening<F> {
    fn load(&mut self, addr: usize, size: usize) -> u64 {
        let offset = addr - self.base;
        if offset == SEQ {
            self.seq_loads += 1;
            if self.seq_loads.is_multiple_of(2) {
                (self.intervene)(&mut self.memory);
            }
        }
        load_le(&self.memory, offset, size)
    }
    fn store(&mut self, _: usize, _: usize, _: u64) {
        panic!("the reader stores");
    }
    fn barrier(&mut self) {}
    fn is_32_bit(&self) -> bool {
        false
    }
}
fn intervening<F: FnMut(&mut [u8]) + 'static>(
    memory: &[u64],
    intervene: F,
) -> Rc<RefCell<Intervening<F>>> {
    Rc::new(RefCell::new(Intervening {
        memory: bytes(memory),
        base: memory.as_ptr() as usize,
        seq_loads: 0,
        intervene,
    }))
}

#[test]
fn only_equal_sequences_are_accepted() {
    for newer in [1, 2, 3] {
        let (mut memory, len) = region(4);
        let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
        tx.write(&5, None, 0);
        let bus = intervening(&memory, move |memory| {
            let seq = load_le(memory, SEQ, 4);
            store_le(memory, SEQ, 4, seq + newer);
        });
        assert_eq!(
            bus::run(&bus, || rx.read(|| 0)),
            Err(ReadError::Busy),
            "+{newer}"
        );
        assert_eq!(bus.borrow().seq_loads, 6, "three tries");
    }
}

#[test]
fn busy_returns_no_value() {
    let (mut memory, len) = region(4);
    let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
    assert_eq!(rx.read(|| 0), Ok(None));
    tx.write(&5, None, 0);
    assert_eq!(rx.read(|| 0).unwrap().unwrap().value, 5);
    let bus = intervening(&memory, |memory| {
        let seq = load_le(memory, SEQ, 4);
        store_le(memory, SEQ, 4, seq + 1);
    });
    for _ in 0..3 {
        assert_eq!(bus::run(&bus, || rx.read(|| 0)), Err(ReadError::Busy));
    }
    // A writer that stops within the tries is read.
    let mut interventions = 0;
    let bus = intervening(&memory, move |memory| {
        interventions += 1;
        if interventions < 3 {
            let seq = load_le(memory, SEQ, 4);
            store_le(memory, SEQ, 4, seq + 2);
        }
    });
    assert_eq!(bus::run(&bus, || rx.read(|| 0)).unwrap().unwrap().value, 5);
}

#[test]
fn all_ones_are_no_value() {
    let (mut memory, len) = region(4);
    let base = memory.as_mut_ptr().cast::<u8>();
    let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
    // A value of all ones is one; a link that goes down during the copy never gives one.
    tx.write(&u32::MAX, None, 0);
    assert_eq!(rx.read(|| 0).unwrap().unwrap().value, u32::MAX);
    let bus = intervening(&memory, |memory| memory.fill(0xff));
    assert_eq!(bus::run(&bus, || rx.read(|| 0)), Err(ReadError::Down));
    // The next try finds the link down and does not go on.
    assert_eq!(bus.borrow().seq_loads, 3);
    memory.fill(u64::MAX);
    assert_eq!(rx.read(|| 0), Err(ReadError::Down));
    unsafe {
        let tx = LatestTx::<u32>::attach(base, len, 2);
        assert_eq!(tx.err(), Some(Error::LinkLost));
        let rx = LatestRx::<u32>::attach(base, len, || 0);
        assert_eq!(rx.err(), Some(Error::LinkLost));
    }
}

/// Whether a read is accepted that starts at `start` and whose copy ends `stall` µs later.
fn accepts(start: u64, stall: u64, whole_cycle: bool) -> bool {
    let (mut memory, len) = region(4);
    let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
    tx.write(&5, None, 0);
    let clock = Rc::new(Cell::new(start));
    let ticking = clock.clone();
    let bus = intervening(&memory, move |memory| {
        ticking.set(ticking.get().wrapping_add(stall));
        if whole_cycle {
            // 2^32 - 2 publications: the same `seq`, another value in its face.
            store_le(memory, 16 + latest_stride(4) + 16, 4, 6);
        }
    });
    bus::run(&bus, || rx.read(|| clock.get())).is_ok()
}

#[test]
fn a_full_wrap_during_a_copy_is_discarded() {
    // Fastest conceivable cycle: 24 bytes per publication at 2 GB/s.
    let cycle = (u64::from(u32::MAX) - 1) * 24 / 2_000;
    assert!(cycle > 50 * LATEST_READ_MAX.as_micros() as u64);
    for start in [0, 1 << 31, u64::from(u32::MAX), 1 << 40] {
        assert!(!accepts(start, cycle, true));
        // A stall that looks short to a 32-bit clock.
        for short in [0, 1, 500_000, 1_000_000] {
            assert!(!accepts(start, (1 << 32) + short, true));
            assert!(!accepts(start, (1 << 33) + short, true));
        }
        // The bound is exactly 1 s.
        assert!(accepts(start, 1_000_000, false));
        assert!(!accepts(start, 1_000_001, false));
    }
    // A clock that runs backwards proves nothing.
    assert!(!accepts(1 << 40, 0u64.wrapping_sub(1), false));
}

/// The writer may die after any of its stores; those it issued still land.
#[test]
fn a_killed_writer_leaves_the_last_commit() {
    let (mut memory, len) = region(4);
    let base = memory.as_mut_ptr().cast::<u8>();
    let recorder = Recorder::new(&memory, false);
    let (initial, last) = bus::run(&recorder, || {
        let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 2) }.unwrap();
        tx.write(&value(1), stamp(1), 1);
        tx.write(&value(2), stamp(2), 2);
        let initial = recorder.borrow().memory.clone();
        Recorder::take(&recorder);
        tx.write(&value(3), stamp(3), 3);
        (initial, Recorder::take(&recorder))
    });
    let mut commits = [0; 2];
    for issued in 0..=last.len() {
        let states = landings(initial.clone(), &last[..issued], &mut |_| 0);
        let landed = states.last().unwrap();
        for (word, b) in memory.iter_mut().zip(landed.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*b);
        }
        let seq = load_le(landed, SEQ, 4) as u32;
        commits[seq as usize - 2] += 1;

        let mut rx = unsafe { LatestRx::<u32>::attach(base, len, || 0) }.unwrap();
        let got = rx.read(|| 0).unwrap().unwrap();
        assert_eq!((got.value, got.arm), (value(seq), seq));
        let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 4) }.unwrap();
        tx.write(&value(9), stamp(9), 9);
        assert_eq!(load_le(&bytes(&memory), SEQ, 4) as u32, seq + 1);
        let got = rx.read(|| 0).unwrap().unwrap();
        assert_eq!((got.value, got.arm, got.generation), (value(9), 9, 4));
    }
    assert!(commits[0] > 0 && commits[1] > 0);
}

#[test]
fn age_is_an_upper_bound() {
    let us = Duration::from_micros;
    let (mut memory, len) = region(4);
    let base = memory.as_mut_ptr().cast::<u8>();
    let (mut tx, mut rx) = attach::<u32>(&mut memory, len);
    let mut age = |now: u64| rx.read(|| now).unwrap().map(|s| s.age_max);
    assert_eq!(age(100), None);
    tx.write(&1, None, 0); // anywhere in 100..1000
    assert_eq!(age(1000), Some(Some(us(900))));
    // The same value gets older; seeing it does not make it fresh.
    assert_eq!(age(5000), Some(Some(us(4900))));
    tx.write(&2, None, 0);
    assert_eq!(age(6000), Some(Some(us(1000))));
    // It may be arbitrarily old for a reader that came later.
    let mut late = unsafe { LatestRx::<u32>::attach(base, len, || 7000) }.unwrap();
    let mut age = |now: u64| late.read(|| now).unwrap().unwrap().age_max;
    assert_eq!((age(7000), age(8000)), (None, None));
    tx.write(&3, None, 0);
    assert_eq!(age(9000), Some(us(1000)));
}

/// `age_max` against the real age, over pseudo-random histories.
#[test]
fn age_is_an_upper_bound_in_every_history() {
    let mut random = 1u32;
    let mut random = move |n: u32| {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random % n
    };
    let mut bounded = 0;
    for _ in 0..500 {
        let (mut memory, len) = region(4);
        let base = memory.as_mut_ptr().cast::<u8>();
        let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 2) }.unwrap();
        let mut time = 0u64;
        let mut published_at = None;
        let mut readers = Vec::new();
        for _ in 0..60 {
            time += u64::from(random(1000));
            match random(6) {
                0 => {
                    tx.write(&1, None, 0);
                    published_at = Some(time);
                }
                1 => readers.push(unsafe { LatestRx::<u32>::attach(base, len, || time) }.unwrap()),
                _ if !readers.is_empty() => {
                    let n = random(readers.len() as u32) as usize;
                    // The read takes a while. The writer may publish before the second look at
                    // the clock, too late for this read.
                    let end = time + u64::from(random(50));
                    let published_meanwhile = random(2) == 0;
                    let mut looks = 0;
                    let now = || {
                        looks += 1;
                        if looks == 2 && published_meanwhile {
                            tx.write(&1, None, 0);
                        }
                        if looks == 1 { time } else { end }
                    };
                    let snapshot = readers[n].read(now).unwrap();
                    assert_eq!(snapshot.is_some(), published_at.is_some());
                    if let Some(bound) = snapshot.and_then(|s| s.age_max) {
                        let age = Duration::from_micros(end - published_at.unwrap());
                        assert!(bound >= age, "{bound:?} < {age:?}");
                        bounded += 1;
                    }
                    if looks == 2 && published_meanwhile {
                        published_at = Some(time);
                    }
                    time = end;
                }
                _ => {}
            }
        }
    }
    assert!(bounded > 1000, "{bounded}");
}

/// A reader that attaches to a published value still bounds the age of the next one.
#[test]
fn attaching_to_a_published_value_bounds_the_next_age() {
    let (mut memory, len) = region(4);
    let base = memory.as_mut_ptr().cast::<u8>();
    let mut tx = unsafe { LatestTx::<u32>::attach(base, len, 2) }.unwrap();
    tx.write(&1, None, 0);
    let mut rx = unsafe { LatestRx::<u32>::attach(base, len, || 100) }.unwrap();
    // The value that was there at attach may be arbitrarily old.
    let mut same = unsafe { LatestRx::<u32>::attach(base, len, || 100) }.unwrap();
    assert_eq!(same.read(|| 150).unwrap().unwrap().age_max, None);
    tx.write(&2, None, 0);
    let snapshot = rx.read(|| 150).unwrap().unwrap();
    assert_eq!(snapshot.value, 2);
    assert_eq!(snapshot.age_max, Some(Duration::from_micros(50)));
}
