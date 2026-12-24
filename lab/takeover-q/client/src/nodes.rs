//! The raw mappings of one process, and the lock under test.
use crate::observer::word;
use crate::plan::{LANES, OWNER, SEQ, Store};
use crate::shared::Shared;
use crate::{Fail, Result};
use rp1_proto::{LINK_PHYS, SHM_PHYS, barrier, lab, link, shm, status, uio, wake::mailbox};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

/// Bytes of the `rp1:link` mapping.
pub const LINK_LEN: usize = 0x4000;
/// From one lane to the next: a line and a word pair, so no two lanes share a line.
const LANE_STEP: usize = 72;
/// Bytes of link SRAM that the lanes span.
pub const LANES_LEN: usize = LANE_STEP * (LANES - 1) + 8;
/// The byte of `rp1:link` that stands for an endpoint's lock.
const LOCK: i64 = 15;
/// Set to a directory with the files `link`, `header` and `shm` for a run without the CM5.
#[cfg(any(test, feature = "fake"))]
pub const FAKE: &str = "TAKEOVER_Q_FAKE";

struct Page {
    base: *mut u8,
    len: usize,
    file: File,
}
impl Page {
    fn map(file: File, len: usize, write: bool) -> io::Result<Self> {
        let access = libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 };
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                access,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let page = Self {
            base: base.cast(),
            len,
            file,
        };
        if unsafe { libc::madvise(base, len, libc::MADV_DONTFORK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(page)
    }
    fn at<T>(&self, offset: usize) -> *mut T {
        assert!(offset.is_multiple_of(size_of::<T>()) && offset + size_of::<T>() <= self.len);
        unsafe { self.base.add(offset).cast() }
    }
    fn read(&self, offset: usize) -> u32 {
        unsafe { self.at::<u32>(offset).read_volatile() }
    }
    fn write(&self, offset: usize, value: u32) {
        unsafe { self.at::<u32>(offset).write_volatile(value) };
    }
}
impl Drop for Page {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.cast(), self.len) };
    }
}

/// Open the one node `rp1:<name>` after checking its address and size.
fn node(name: &str, phys: u64, len: usize, write: bool) -> std::result::Result<File, String> {
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(write)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    #[cfg(any(test, feature = "fake"))]
    if let Some(dir) = std::env::var_os(FAKE) {
        return open(&Path::new(&dir).join(name));
    }
    let text = |path: PathBuf| fs::read_to_string(&path).map_err(|e| format!("{path:?}: {e}"));
    let mut found = Vec::new();
    for entry in fs::read_dir("/sys/class/uio").map_err(|e| format!("/sys/class/uio: {e}"))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if text(path.join("name"))?.trim().strip_prefix("rp1:") == Some(name) {
            found.push(path);
        }
    }
    let [path] = &found[..] else {
        return Err(format!("{} UIO nodes named rp1:{name}", found.len()));
    };
    for (field, want) in [("addr", phys), ("size", len as u64), ("offset", 0)] {
        let text = text(path.join("maps/map0").join(field))?;
        if u64::from_str_radix(text.trim().trim_start_matches("0x"), 16) != Ok(want) {
            return Err(format!("rp1:{name} {field} is {}", text.trim()));
        }
    }
    let name = path.file_name().ok_or("invalid UIO path")?;
    open(&Path::new("/dev").join(name))
}

pub struct Nodes {
    link: Page,
    header: Page,
    shm: Page,
    /// Where the block starts in `shm`.
    block: usize,
    /// A fresh open of the link's node, not a copy of the mapping's descriptor.
    lock: File,
    lanes: usize,
}

const GENERATION: usize = 12;
const EPOCH: usize = 56;

impl Nodes {
    pub fn open(shared: &Shared) -> std::result::Result<Self, String> {
        let job = &shared.job;
        let [lanes, offset, len] =
            [&job.lanes, &job.block_offset, &job.block_len].map(|w| w.load(Relaxed) as usize);
        let mapped = |name: &str, phys, len, write| {
            Page::map(node(name, phys, len, write)?, len, write)
                .map_err(|e| format!("rp1:{name}: {e}"))
        };
        let link = mapped(uio::LINK, LINK_PHYS, LINK_LEN, true)?;
        set_lock(&link.file, 0, libc::F_RDLCK as _).map_err(|e| format!("rp1:link byte 0: {e}"))?;
        let header = mapped(uio::HEADER, SHM_PHYS, shm::HEADER_REGION_SIZE, false)?;
        // The block is the last region, so the node ends with it.
        let start = shm::HEADER_REGION_SIZE;
        let block = offset - start;
        let shm = mapped(uio::SHM, SHM_PHYS + start as u64, block + len, true)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/proc/self/fd/{}", link.file.as_raw_fd()))
            .map_err(|e| format!("rp1:link again: {e}"))?;
        // Touch each page once, so that no store of the script takes a fault.
        link.read(status::EPOCH);
        header.read(EPOCH);
        shm.read(block + 4);
        Ok(Self {
            link,
            header,
            shm,
            block,
            lock,
            lanes,
        })
    }

    pub fn lock_fd(&self) -> i32 {
        self.lock.as_raw_fd()
    }
    /// One try. `false` while another open file holds the byte.
    pub fn try_lock(&self) -> Result<bool> {
        match set_lock(&self.lock, LOCK, libc::F_WRLCK as _) {
            Ok(()) => Ok(true),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) => Ok(false),
            Err(_) => Err(Fail::Lock),
        }
    }
    pub fn unlock(&self) -> Result<()> {
        set_lock(&self.lock, LOCK, libc::F_UNLCK as _).map_err(|_| Fail::Lock)
    }

    /// A link word. All ones is a dead link, and nothing may touch it again.
    pub fn link_word(&self, offset: usize) -> Result<u32> {
        match self.link.read(offset) {
            u32::MAX => Err(Fail::AllOnes),
            word => Ok(word),
        }
    }
    pub fn lab(&self, word: usize) -> Result<u32> {
        self.link_word(lab::START + 4 * word)
    }
    pub fn owner(&self) -> Result<u32> {
        self.lab(word::OWNER)
    }
    /// `CMD`, which only S stores.
    pub fn set_command(&self, value: u32) {
        self.link.write(lab::START + 4 * word::CMD, value);
    }

    fn offset(&self, place: usize) -> usize {
        match place {
            OWNER => lab::START + 4 * word::OWNER,
            1..SEQ => self.lanes + LANE_STEP * ((place - 1) / 2) + 4 * ((place - 1) % 2),
            _ => panic!("place {place} is not in link SRAM"),
        }
    }
    /// Where a store to the owner word or a lane goes.
    pub fn target<T>(&self, store: &Store) -> *mut T {
        assert_eq!(size_of::<T>(), if store.pair { 8 } else { 4 });
        self.link.at(self.offset(store.place))
    }
    pub fn store(&self, store: &Store) {
        if store.pair {
            let value = u64::from(store.value[0]) | u64::from(store.value[1]) << 32;
            unsafe { self.target::<u64>(store).write_volatile(value) };
        } else {
            unsafe { self.target::<u32>(store).write_volatile(store.value[0]) };
        }
    }
    /// Both halves of a lane, in one load.
    pub fn lane(&self, lane: usize) -> Result<[u32; 2]> {
        assert!(lane < LANES);
        let at = self.link.at::<u64>(self.lanes + LANE_STEP * lane);
        let value = unsafe { at.read_volatile() };
        let halves = [value as u32, (value >> 32) as u32];
        if halves.contains(&u32::MAX) {
            return Err(Fail::AllOnes);
        }
        Ok(halves)
    }

    fn block_word(&self, offset: usize) -> u32 {
        self.shm.read(self.block + offset)
    }
    /// The block's sequence and payload; its flags are left alone.
    pub fn block(&self) -> [u32; 9] {
        std::array::from_fn(|i| self.block_word(if i == 0 { 0 } else { 4 + 4 * i }))
    }
    pub fn block_flags(&self) -> u32 {
        self.block_word(4)
    }
    /// One whole write section.
    pub fn publish(&self, block: &[u32]) {
        self.shm.write(self.block, block[0] - 1);
        barrier();
        for (i, value) in block[1..9].iter().enumerate() {
            self.shm.write(self.block + 8 + 4 * i, *value);
        }
        barrier();
        self.shm.write(self.block, block[0]);
        barrier();
    }

    /// The words that every open and close compares.
    pub fn session(&self) -> Result<[u32; 7]> {
        let boot = self.link_word(mailbox::BOOT_EPOCH)?;
        let abi = self.link_word(status::ABI)?;
        let epoch = self.link_word(status::EPOCH)?;
        let shared = self.link_word(link::SHM_STATUS)?;
        let generation = self.header.read(GENERATION);
        barrier();
        let header_epoch = self.header.read(EPOCH);
        barrier();
        let published = self.link_word(link::SHM_GENERATION)?;
        barrier();
        Ok([
            boot,
            abi,
            epoch,
            shared,
            generation,
            header_epoch,
            published,
        ])
    }
    pub fn check_session(&self, shared: &Shared) -> Result<()> {
        let want = shared.job.session.each_ref().map(|w| w.load(Relaxed));
        if self.session()? != want {
            return Err(Fail::Session);
        }
        Ok(())
    }
}

/// A whole-file description lock of one byte.
pub fn byte(byte: i64, kind: i16) -> libc::flock {
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = kind as _;
    range.l_whence = libc::SEEK_SET as _;
    range.l_start = byte as _;
    range.l_len = 1;
    range
}
fn set_lock(file: &File, at: i64, kind: i16) -> io::Result<()> {
    let range = byte(at, kind);
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &range) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
/// The unlock of the byte under test, for [`crate::system::Release`].
pub fn unlock_range() -> libc::flock {
    byte(LOCK, libc::F_UNLCK as _)
}
