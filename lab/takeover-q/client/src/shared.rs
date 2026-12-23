//! Ordinary memory that all processes of a run share. Nothing here is device memory.
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// Posted with the number of the trial, so nothing has to be cleared between trials.
#[repr(C)]
#[derive(Default)]
pub struct Flags {
    pub o_ready: AtomicU32,
    pub m_ready: AtomicU32,
    pub h_ready: AtomicU32,
    pub s_unlocked: AtomicU32,
    pub o_locked: AtomicU32,
    pub s_contends: AtomicU32,
    pub m_contends: AtomicU32,
    pub m_locked: AtomicU32,
    pub h_go: AtomicU32,
    pub h_done: AtomicU32,
    pub s_done: AtomicU32,
}

/// What a worker saves. It writes each value before the instruction that may end it.
#[repr(C)]
#[derive(Default)]
pub struct Saved {
    pub words: [AtomicU32; 4],
    /// The clock before the last store, or after the lock.
    pub stamp: AtomicU64,
    pub cpu_start: AtomicU32,
    pub cpu_end: AtomicU32,
    /// Why the worker gave up, a [`crate::Fail`] code, or 0.
    pub failed: AtomicU32,
}
impl Saved {
    pub fn clear(&self) {
        for word in &self.words {
            word.store(0, Relaxed);
        }
        self.stamp.store(0, Relaxed);
        self.cpu_start.store(u32::from(u8::MAX), Relaxed);
        self.cpu_end.store(u32::from(u8::MAX), Relaxed);
        self.failed.store(0, Relaxed);
    }
}

/// What a worker needs to compute the plan of its trial and to check the link.
#[repr(C)]
#[derive(Default)]
pub struct Job {
    pub seed: AtomicU64,
    pub units: AtomicU32,
    pub controls: AtomicU32,
    pub slot: AtomicU32,
    pub trial: AtomicU32,
    /// `sram_offset` of the lanes, offset and length of `q`.
    pub lanes: AtomicU32,
    pub block_offset: AtomicU32,
    pub block_len: AtomicU32,
    /// The words of SESSION as they were after the link's startup.
    pub session: [AtomicU32; 7],
}

pub const RECORDS: usize = 512;
const RECORD_LEN: usize = 2048;
pub const LINES: usize = 256;
const LINE_LEN: usize = 512;

/// A single-writer, single-reader queue of byte strings.
#[repr(C)]
pub struct Queue<const N: usize, const LEN: usize> {
    head: AtomicU32,
    tail: AtomicU32,
    lens: [AtomicU32; N],
    slots: [std::cell::UnsafeCell<[u8; LEN]>; N],
}
impl<const N: usize, const LEN: usize> Queue<N, LEN> {
    /// False when the queue is full.
    pub fn push(&self, bytes: &[u8]) -> bool {
        assert!(bytes.len() <= LEN);
        let head = self.head.load(Relaxed);
        if head.wrapping_sub(self.tail.load(Acquire)) as usize == N {
            return false;
        }
        let at = head as usize % N;
        // The reader leaves a slot between `tail` and `head` alone until `head` has moved.
        let slot = unsafe { &mut *self.slots[at].get() };
        slot[..bytes.len()].copy_from_slice(bytes);
        self.lens[at].store(bytes.len() as u32, Relaxed);
        self.head.store(head.wrapping_add(1), Release);
        true
    }
    pub fn pop(&self, out: &mut Vec<u8>) -> bool {
        let tail = self.tail.load(Relaxed);
        if tail == self.head.load(Acquire) {
            return false;
        }
        let at = tail as usize % N;
        let len = self.lens[at].load(Relaxed) as usize;
        let slot = unsafe { &*self.slots[at].get() };
        out.extend_from_slice(&slot[..len]);
        self.tail.store(tail.wrapping_add(1), Release);
        true
    }
}

#[repr(C)]
pub struct Shared {
    pub heartbeat: AtomicU32,
    /// S has started the trials: from now on the supervisor watches the heartbeat.
    pub running: AtomicU32,
    pub load: AtomicU32,
    pub load_seen: [AtomicU32; 4],
    pub load_mib: AtomicU32,
    pub job: Job,
    pub flags: Flags,
    pub o: Saved,
    pub m: Saved,
    pub h: Saved,
    pub records: Queue<RECORDS, RECORD_LEN>,
    pub lines: Queue<LINES, LINE_LEN>,
}

/// The mapped `memfd`. It is inherited over `exec`; every other descriptor is closed there.
pub struct Memory {
    file: File,
    base: *mut Shared,
}
impl Memory {
    pub fn create() -> std::io::Result<Self> {
        let fd = unsafe { libc::memfd_create(c"takeover-q".as_ptr(), 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(size_of::<Shared>() as u64)?;
        Self::map(file)
    }
    pub fn inherited(fd: i32) -> std::io::Result<Self> {
        Self::map(unsafe { File::from_raw_fd(fd) })
    }
    fn map(file: File) -> std::io::Result<Self> {
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<Shared>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file,
            base: base.cast(),
        })
    }
    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }
}
impl std::ops::Deref for Memory {
    type Target = Shared;
    /// A new `memfd` is all zeros, which is a valid `Shared`.
    fn deref(&self) -> &Shared {
        unsafe { &*self.base }
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.cast(), size_of::<Shared>()) };
    }
}
