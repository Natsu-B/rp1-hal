//! The newest value of one writer, read without ever blocking it (protocol.md §5.1).
//!
//! Two faces and one commit word. The writer fills the face that is not published and then
//! stores `seq`; `seq & 1` selects the face. Unstable: the wire layout is not frozen yet.
//!
//! Cross-processor use relies on the mapping's I/O semantics. The aligned 32-bit commit
//! access must be indivisible at the peer, and the barriers and window must preserve the
//! order of the face stores, commit and next reuse. A reader can copy a face during reuse.
//! The bytes are valid for `T: Message`, and the second sequence load discards that copy:
//! reuse follows an intervening commit, and the time limit rules out a full sequence wrap.
//! The host model checks the protocol under these assumptions. Ordering and access width
//! on the actual mappings still need hardware verification.
use super::Error;
use super::access::{aligned, copy_from_mapping, copy_to_mapping, ld, read_value, st};
use crate::{Message, barrier};
use core::{marker::PhantomData, mem::size_of, num::NonZeroU64, ptr, time::Duration};

/// `seq`, the commit word. 0 = never written, all ones = no memory answered.
const SEQ: usize = 0;
/// What a load returns when the link to the other side is gone. Never a sequence.
const ALL_ONES: u32 = u32::MAX;
/// The first face; `seq` and three zero words precede it.
const FACES: usize = 16;
/// `stamp` u64, `generation` u32, `arm` u32; the value follows.
const FACE_HEADER: usize = 16;

/// Largest value. RP1 reads a face word by word, so a large value costs a long copy.
pub const LATEST_MAX: usize = 1024;

/// Longest read that is accepted.
///
/// `seq` repeats after 2^32 - 2 publications. When every publication crosses the link (at least
/// 24 bytes at the 2 GB/s of x4 PCIe 2.0, 12 ns), a whole cycle takes more than 51 s, so a read
/// this short cannot contain one and equal sequences mean that nothing was published. A writer
/// that stores to its own local memory is not bounded by the link; such a placement needs its
/// own bound from the writer's fastest publication rate (protocol.md §5.1).
pub const LATEST_READ_MAX: Duration = Duration::from_secs(1);

/// Distance of the two faces. A multiple of 8: each face starts aligned for the `u64` stamp,
/// and the 8-byte copies of a 64-bit host stay inside it.
pub const fn latest_stride(elem: usize) -> usize {
    FACE_HEADER + ((elem + 7) & !7)
}
/// Bytes of a `latest` region.
pub const fn latest_size(elem: usize) -> usize {
    FACES + 2 * latest_stride(elem)
}
/// The sequence after `seq`: never 0 or all ones, and the faces keep alternating when it wraps.
const fn next(seq: u32) -> u32 {
    if seq >= ALL_ONES - 1 { 1 } else { seq + 1 }
}
const fn face(seq: u32, elem: usize) -> usize {
    FACES + (seq & 1) as usize * latest_stride(elem)
}

fn check_region<T>(base: *const u8, len: usize) -> Result<(), Error> {
    let size = size_of::<T>();
    if aligned(base) && size != 0 && size <= LATEST_MAX && len >= latest_size(size) {
        Ok(())
    } else {
        Err(Error::Layout)
    }
}

/// The writer. One per region.
pub struct LatestTx<T> {
    base: *mut u8,
    seq: u32,
    generation: u32,
    _t: PhantomData<fn(T)>,
}
unsafe impl<T> Send for LatestTx<T> {}
impl<T: Message> LatestTx<T> {
    /// Continue after the last publication. `generation` is the session's `SHM_GENERATION`;
    /// every publication of this handle carries it.
    ///
    /// Reading `seq` back through the writer's own window also makes the posted stores of a
    /// writer that died land before the first store of this one. `Err(LinkLost)` if it reads all
    /// ones: the window is gone.
    ///
    /// # Safety
    /// `base` is writable, 8-byte aligned, and valid for `len` bytes for the handle's lifetime.
    /// The region was zeroed before its first use, and this handle is its only writer.
    /// For concurrent use it must be an I/O mapping outside all Rust allocations, visible
    /// to an external processor, with volatile access and the ordering and commit semantics
    /// described above. Concurrent readers must run outside this Rust program.
    /// Ordinary Rust memory may be used only when conflicting accesses cannot run concurrently.
    /// Every reader of the region uses the same `T` (same `Message::TYPE_ID`): the length check
    /// alone accepts a `[u8; 9]` writer and a `u32` reader, whose faces then start at different
    /// offsets.
    pub unsafe fn attach(base: *mut u8, len: usize, generation: u32) -> Result<Self, Error> {
        check_region::<T>(base, len)?;
        let seq = unsafe { ld(base, SEQ) };
        if seq == ALL_ONES {
            return Err(Error::LinkLost);
        }
        Ok(Self {
            base,
            seq,
            generation,
            _t: PhantomData,
        })
    }
    /// Publish `value`. `stamp` is the sampling time (RP1 timer, µs); `arm` is the lease
    /// generation it was computed under, 0 without a lease.
    ///
    /// Data alone needs no readback. A notification on another path does: read back through
    /// this window before sending it.
    pub fn write(&mut self, value: &T, stamp: Option<NonZeroU64>, arm: u32) {
        let seq = next(self.seq);
        let stamp = stamp.map_or(0, NonZeroU64::get);
        let header = [stamp as u32, (stamp >> 32) as u32, self.generation, arm].map(u32::to_le);
        // SAFETY: the face lies inside the region (`check_region`), starts 8-byte aligned and
        // is not the published one.
        unsafe {
            let face = self.base.wrapping_add(face(seq, size_of::<T>()));
            copy_to_mapping(face, header.as_ptr().cast(), FACE_HEADER);
            let data = face.wrapping_add(FACE_HEADER);
            copy_to_mapping(data, ptr::from_ref(value).cast(), size_of::<T>());
            barrier();
            st(self.base, SEQ, seq);
            // The next publication reuses the other face. A reader may still be copying it,
            // and only the commit above tells it so.
            barrier();
        }
        self.seq = seq;
    }
}

/// One published value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Snapshot<T> {
    pub value: T,
    /// When the value was sampled, if the writer knows.
    pub stamp: Option<NonZeroU64>,
    /// At most this much time passed since the publication, up to the end of the read. `None`
    /// if the value was already there when this reader attached.
    pub age_max: Option<Duration>,
    /// `SHM_GENERATION` of the session the writer belongs to.
    pub generation: u32,
    /// The lease generation the value was computed under, 0 without a lease.
    pub arm: u32,
}

/// Why a read has no value. The caller decides whether an earlier snapshot may still be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReadError {
    /// The writer kept publishing during the read, or the read took too long.
    Busy,
    /// `seq` reads all ones: the link to the memory is gone.
    Down,
}

/// A reader. Keeps no copy of the value.
pub struct LatestRx<T> {
    base: *const u8,
    /// `seq` of the last value read, or the one seen at attach.
    seq: u32,
    /// Start of the last successful read that did not see `seq`.
    unseen_at: Option<u64>,
    /// Start of the last successful read.
    read_at: Option<u64>,
    _t: PhantomData<fn() -> T>,
}
unsafe impl<T> Send for LatestRx<T> {}
impl<T: Message> LatestRx<T> {
    const TRIES: u32 = 3;

    /// `now` is the clock later reads use, see [`Self::read`]. `Err(LinkLost)` if `seq` reads all
    /// ones.
    ///
    /// # Safety
    /// `base` is readable, 8-byte aligned, and valid for `len` bytes for the handle's lifetime.
    /// For concurrent use with a writer it must be an I/O mapping outside all Rust allocations,
    /// visible to an external processor, with volatile access and the ordering and commit
    /// semantics described above. A concurrent writer must run outside this Rust program.
    /// Ordinary Rust memory may be used only when conflicting accesses cannot run concurrently.
    /// The region is not zeroed or reinitialized while this reader exists: a new writer session
    /// first ends the old readers and lets their reads finish (a reinitialized region can repeat
    /// a `seq` with another generation's value).
    /// The writer uses the same `T` (same `Message::TYPE_ID`), see [`LatestTx::attach`].
    pub unsafe fn attach(
        base: *const u8,
        len: usize,
        now: impl FnOnce() -> u64,
    ) -> Result<Self, Error> {
        check_region::<T>(base, len)?;
        let start = now();
        let seq = unsafe { ld(base, SEQ) };
        if seq == ALL_ONES {
            return Err(Error::LinkLost);
        }
        // The value already there may be arbitrarily old, but any later one was published
        // after `start`: keep the observed `seq` as the last one seen.
        Ok(Self {
            base,
            seq,
            unseen_at: None,
            read_at: Some(start),
            _t: PhantomData,
        })
    }
    /// The newest value, `None` if there is none yet. Tries at most three times.
    /// Returns `Busy` with no value if all three attempts are invalidated or time out.
    ///
    /// `now` is a monotonic 64-bit clock in µs that keeps running while this reader does not:
    /// `CLOCK_BOOTTIME` on Linux, the RP1 timer on RP1. A process can be stopped and the system
    /// suspended in the middle of a copy, and `CLOCK_MONOTONIC` does not count the suspend. A
    /// 32-bit clock wraps within such a pause.
    ///
    /// If the reader can run continuously across all three attempts, each full attempt takes at
    /// most one second, and commits are separated by at least four times the worst-case attempt
    /// duration, publishing cannot exhaust the retries.
    /// Without that, `Busy` is possible with any writer period: a reader preempted between its
    /// tries can overlap a different publication each time. A caller that needs a value keeps
    /// the last snapshot or reads again.
    pub fn read(&mut self, mut now: impl FnMut() -> u64) -> Result<Option<Snapshot<T>>, ReadError> {
        for _ in 0..Self::TRIES {
            match self.try_read(&mut now) {
                Err(ReadError::Busy) => {}
                result => return result,
            }
        }
        Err(ReadError::Busy)
    }
    pub(super) fn try_read(
        &mut self,
        now: &mut impl FnMut() -> u64,
    ) -> Result<Option<Snapshot<T>>, ReadError> {
        let start = now();
        let seq = unsafe { ld(self.base, SEQ) };
        match seq {
            0 => {
                self.read_at = Some(start);
                return Ok(None);
            }
            ALL_ONES => return Err(ReadError::Down),
            _ => {}
        }
        barrier();
        let mut header = [0u32; FACE_HEADER / 4];
        // SAFETY: the face lies inside the region (`check_region`) and starts 8-byte aligned.
        let value = unsafe {
            let face = self.base.wrapping_add(face(seq, size_of::<T>()));
            copy_from_mapping(header.as_mut_ptr().cast(), face, FACE_HEADER);
            read_value(face.wrapping_add(FACE_HEADER))
        };
        barrier();
        // Not `seq + 1` either: once that is committed, the writer may be reusing this face.
        let unchanged = unsafe { ld(self.base, SEQ) } == seq;
        let end = now();
        let in_time = end
            .checked_sub(start)
            .is_some_and(|us| us <= LATEST_READ_MAX.as_micros() as u64);
        if !unchanged || !in_time {
            return Err(ReadError::Busy);
        }
        if seq != self.seq {
            self.seq = seq;
            self.unseen_at = self.read_at;
        }
        self.read_at = Some(start);
        let [low, high, generation, arm] = header.map(u32::from_le);
        Ok(Some(Snapshot {
            value,
            stamp: NonZeroU64::new(u64::from(high) << 32 | u64::from(low)),
            age_max: self
                .unseen_at
                .map(|at| Duration::from_micros(end.saturating_sub(at))),
            generation,
            arm,
        }))
    }
}
