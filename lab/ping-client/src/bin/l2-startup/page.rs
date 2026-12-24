//! Raw access to `rp1:link`, for the lab stores that `rp1_linux` refuses: the owner word, a bad
//! request, and a LAB word while the epoch is odd. Also proc0's doorbell force and its readback.
use super::Result;
use rp1_proto::{
    DOORBELL_PHYS, LINK_PHYS, SHM_PHYS, barrier, lab, link,
    note::{LAB, LINK_WAKE, Lab, LinkWake, Note, SHM_REGION, ShmRegion},
    status, uio,
    wake::{mailbox, owner},
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

const LEN: usize = 0x4000;
const NOTE: &str = "/sys/firmware/devicetree/base/rp1-firmware/rp1,note";

/// Proc0's forced interrupts of IO_BANK0, and its SET alias. A force stays until RP1 acks it.
const PROC0_INTF: usize = 0x108;
const PROC0_INTF_SET: usize = 0x2108;

/// The one `/sys/class/uio` entry named `rp1:<name>`.
pub fn uio(name: &str) -> Result<PathBuf> {
    let name = format!("rp1:{name}");
    let mut found = Vec::new();
    for entry in fs::read_dir("/sys/class/uio")? {
        let path = entry?.path();
        if fs::read_to_string(path.join("name"))?.trim() == name {
            found.push(path);
        }
    }
    match (found.pop(), found.len()) {
        (Some(path), 0) => Ok(path),
        (None, _) => Err(format!("missing UIO {name}").into()),
        _ => Err(format!("several UIO nodes named {name}").into()),
    }
}

/// Open the node `rp1:<name>` after checking that it is the `size` bytes at `phys`.
fn node(name: &str, phys: u64, size: usize) -> Result<File> {
    let sys = uio(name)?;
    for (field, want) in [("addr", phys), ("size", size as u64), ("offset", 0)] {
        let text = fs::read_to_string(sys.join("maps/map0").join(field))?;
        if u64::from_str_radix(text.trim().trim_start_matches("0x"), 16) != Ok(want) {
            return Err(format!("rp1:{name} {field} is {}", text.trim()).into());
        }
    }
    let dev = Path::new("/dev").join(sys.file_name().ok_or("invalid UIO path")?);
    Ok(OpenOptions::new().read(true).write(true).open(dev)?)
}

/// The wake record of a firmware that reserves the LAB window; an error for any other firmware.
fn lab_firmware() -> Result<LinkWake> {
    let bytes = fs::read(NOTE)?;
    let note = Note::parse(&bytes).map_err(|e| format!("note: {e:?}"))?;
    let lab = note
        .get(LAB)
        .ok_or("not a lab image: the note has no LAB")?;
    Lab::parse(lab).map_err(|e| format!("LAB: {e:?}"))?;
    let record = note.get(LINK_WAKE).ok_or("the note has no LINK_WAKE")?;
    LinkWake::parse(record.value).map_err(|e| format!("LINK_WAKE: {e:?}").into())
}

/// Proc0's doorbell as its force register shows it.
pub struct Doorbell {
    page: Page,
    bit: u32,
}

impl Doorbell {
    pub fn open(pin: u8) -> Result<Self> {
        Ok(Self {
            page: Page::map(node(uio::DOORBELL, DOORBELL_PHYS, LEN)?)?,
            bit: 1 << pin,
        })
    }

    fn forced(&self) -> Result<u32> {
        match self.page.read(PROC0_INTF) {
            u32::MAX => Err("the doorbell reads all ones: the link is down".into()),
            word => Ok(word),
        }
    }

    /// Set the force and complete the store. RP1 may already have cleared the bit again.
    pub fn ring(&self) -> Result<()> {
        self.page.store(PROC0_INTF_SET, self.bit);
        self.forced().map(drop)
    }

    /// The force is set and proc0 has not acked it.
    pub fn latched(&self) -> Result<bool> {
        Ok(self.forced()? & self.bit != 0)
    }
}

pub struct Page {
    pub(super) base: *mut u8,
    /// The mapped bytes, which `base` is one page of.
    map: (*mut libc::c_void, usize),
    file: File,
    /// The endpoint's lock of a region.
    lock: Option<File>,
}

impl Page {
    /// The link page of a lab firmware and its wake record, with byte 0 of the node held shared
    /// as every client does.
    pub fn open() -> Result<(Self, LinkWake)> {
        let config = lab_firmware()?;
        Ok((Self::link(node(uio::LINK, LINK_PHYS, LEN)?)?, config))
    }

    /// The bytes of the firmware's note.
    pub fn note() -> Result<Vec<u8>> {
        Ok(fs::read(NOTE)?)
    }

    /// The first page of the DDR part of the ring `name`, which holds its control words. An
    /// `owner` takes the ring's lock byte of `link`, as an endpoint of the product does.
    pub fn region(link: &Self, note: &Note<'_>, name: &str, owner: bool) -> Result<Self> {
        let (phys, len) = note.shm_window().ok_or("the firmware has no region")?;
        let (index, region) = note
            .records()
            .filter_map(std::result::Result::ok)
            .filter(|record| record.kind == SHM_REGION)
            .filter_map(|record| ShmRegion::parse(record.value).ok())
            .enumerate()
            .find(|(_, region)| region.name == name)
            .ok_or("the firmware has no such region")?;
        let offset = (SHM_PHYS + u64::from(region.ddr_offset) - phys) as usize;
        let file = node(uio::SHM, phys, len as usize)?;
        let mut page = Self::map_at(file, len as usize, offset)?;
        if owner {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/proc/self/fd/{}", link.file.as_raw_fd()))?;
            lock(&file, (owner::ENDPOINTS + index) as _, libc::F_WRLCK)?;
            page.lock = Some(file);
        }
        Ok(page)
    }

    fn link(file: File) -> Result<Self> {
        lock(&file, 0, libc::F_RDLCK)?;
        Self::map(file)
    }

    pub(super) fn map(file: File) -> Result<Self> {
        Self::map_at(file, LEN, 0)
    }

    /// The page at `offset` of a node of `len` bytes. A UIO maps only from its start.
    fn map_at(file: File, len: usize, offset: usize) -> Result<Self> {
        assert!(offset + LEN <= len);
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self {
            base: unsafe { base.cast::<u8>().add(offset) },
            map: (base, len),
            file,
            lock: None,
        })
    }

    fn word(&self, offset: usize) -> *mut u32 {
        assert!(offset.is_multiple_of(4) && offset < LEN);
        unsafe { self.base.add(offset).cast() }
    }

    pub fn read(&self, offset: usize) -> u32 {
        let word = unsafe { self.word(offset).read_volatile() };
        barrier();
        word
    }

    fn store(&self, offset: usize, value: u32) {
        unsafe { self.word(offset).write_volatile(value) };
        barrier();
    }

    pub fn lab(&self, slot: usize) -> u32 {
        self.read(lab::slot(slot))
    }

    /// Store and read back, which also drains the store to RP1.
    pub fn write(&self, offset: usize, value: u32) -> Result<()> {
        self.store(offset, value);
        match self.read(offset) {
            read if read == value => Ok(()),
            read => Err(format!("link +{offset:#x} reads {read:#x}, wrote {value:#x}").into()),
        }
    }

    /// The first incarnation since the loader, with matching boot epoch and this layout's ABI.
    pub fn check_first(&self) -> Result<()> {
        let epoch = self.read(status::EPOCH);
        let abi = status::abi_version(self.read(status::ABI));
        let boot = self.read(mailbox::BOOT_EPOCH);
        let first = status::FIRST_EPOCH;
        if epoch != first
            || boot != first
            || abi != Some(status::ABI_VERSION)
            || self.read(status::EPOCH) != first
        {
            return Err(format!("epoch={epoch} boot={boot} abi={abi:x?}").into());
        }
        Ok(())
    }

    /// Become the starter: byte 1 exclusive on this file, then its owner word DIRTY. Requires a
    /// link that nobody has started and that no dead starter has left.
    pub fn claim_startup(&self) -> Result<()> {
        lock(&self.file, owner::STARTUP as _, libc::F_WRLCK)?;
        self.check_first()?;
        let previous = self.read(owner::offset(owner::STARTUP));
        let request = self.read(link::SHM_REQUEST);
        let status = self.read(link::SHM_STATUS);
        if !matches!(previous, 0 | owner::CLEAN) || request != 0 || status != 0 {
            return Err(format!(
                "not a fresh link: owner={previous} request={request:#x} status={status:#x}"
            )
            .into());
        }
        self.write(owner::offset(owner::STARTUP), owner::DIRTY)
    }

    /// Hand the link back clean after posting `request`, then release byte 1. Anything unexpected leaves the word
    /// DIRTY, since nobody can then tell what RP1 still has in flight.
    pub fn release_startup(&self, request: u32) -> Result<()> {
        let word = owner::offset(owner::STARTUP);
        let held = [
            self.read(word),
            self.read(link::SHM_REQUEST),
            self.read(link::SHM_STATUS),
            self.read(status::PLAT_PCIE),
        ];
        if held != [owner::DIRTY, request, 0, status::PLAT_PCIE_UP] {
            return Err(format!("owner, request, status, PCIe before release: {held:x?}").into());
        }
        self.check_first()?;
        self.write(word, owner::CLEAN)?;
        lock(&self.file, owner::STARTUP as _, libc::F_UNLCK)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.map.0, self.map.1) };
    }
}

/// A non-blocking OFD lock of one byte, released when `file` closes.
fn lock(file: &File, byte: i64, kind: i32) -> Result<()> {
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = kind as _;
    range.l_whence = libc::SEEK_SET as _;
    range.l_start = byte as _;
    range.l_len = 1;
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &range) } == -1 {
        return Err(format!("rp1:link byte {byte}: {}", io::Error::last_os_error()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: usize = 0x144;

    /// A file in place of the UIO node, opened once per page as two clients would.
    struct Fake(PathBuf);
    impl Fake {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("l2-startup-{}-{name}", std::process::id()));
            File::create(&path).unwrap().set_len(LEN as u64).unwrap();
            let fake = Self(path);
            let page = fake.open();
            for (offset, value) in [
                (status::EPOCH, 2),
                (mailbox::BOOT_EPOCH, 2),
                (status::ABI, status::abi_value(status::ABI_VERSION)),
                (status::PLAT_PCIE, status::PLAT_PCIE_UP),
            ] {
                page.write(offset, value).unwrap();
            }
            fake
        }
        fn open(&self) -> Page {
            Page::link(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&self.0)
                    .unwrap(),
            )
            .unwrap()
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn one_starter_claims_a_fresh_link() {
        let fake = Fake::new("claim");
        let (first, second) = (fake.open(), fake.open());
        first.claim_startup().unwrap();
        assert_eq!(first.read(OWNER), owner::DIRTY);
        // Only the lock can refuse here.
        first.write(OWNER, owner::CLEAN).unwrap();
        let error = second.claim_startup().unwrap_err().to_string();
        assert!(error.contains("byte 1"), "{error}");
        assert_eq!(first.read(OWNER), owner::CLEAN);
        first.write(OWNER, owner::DIRTY).unwrap();
        drop(first);
        // The dead starter's word outlives its lock.
        let error = second.claim_startup().unwrap_err().to_string();
        assert!(error.contains("owner=1"), "{error}");
        second.write(OWNER, owner::CLEAN).unwrap();
        second.claim_startup().unwrap();
    }

    #[test]
    fn a_link_is_released_only_in_the_state_the_poster_left() {
        const BAD: u32 = 0x5251_8003;
        let fake = Fake::new("release");
        let page = fake.open();
        page.claim_startup().unwrap();
        page.write(link::SHM_REQUEST, BAD).unwrap();
        for (offset, value) in [
            (OWNER, 0),
            (link::SHM_REQUEST, 0x5251_000b),
            (link::SHM_STATUS, link::SHM_WINDOW_LOST),
            (status::PLAT_PCIE, 0),
            (status::EPOCH, 4),
        ] {
            let good = page.read(offset);
            page.write(offset, value).unwrap();
            assert!(page.release_startup(BAD).is_err(), "{offset:#x}");
            assert_ne!(page.read(OWNER), owner::CLEAN);
            page.write(offset, good).unwrap();
        }
        page.release_startup(BAD).unwrap();
        assert_eq!(page.read(OWNER), owner::CLEAN);
        // The next starter gets the lock while this page stays open.
        page.write(link::SHM_REQUEST, 0).unwrap();
        fake.open().claim_startup().unwrap();
    }

    #[test]
    fn a_rung_doorbell_is_seen_until_it_is_acked() {
        let fake = Fake::new("doorbell");
        let bell = Doorbell {
            page: fake.open(),
            bit: 1 << 26,
        };
        assert!(!bell.latched().unwrap());
        bell.ring().unwrap();
        assert_eq!(bell.page.read(0x2108), 1 << 26);
        bell.page.write(PROC0_INTF, 1 << 26).unwrap();
        assert!(bell.latched().unwrap());
        bell.page.write(PROC0_INTF, u32::MAX).unwrap();
        assert!(bell.ring().is_err() && bell.latched().is_err());
    }

    #[test]
    fn a_started_or_restarted_link_is_refused_without_a_store() {
        for (offset, value) in [
            (link::SHM_REQUEST, 0x5251_0003),
            (link::SHM_STATUS, 1),
            (status::EPOCH, 4),
            (mailbox::BOOT_EPOCH, 4),
            (status::ABI, 0),
        ] {
            let fake = Fake::new(&format!("refuse-{offset:x}"));
            let page = fake.open();
            page.write(offset, value).unwrap();
            assert!(page.claim_startup().is_err(), "{offset:#x}");
            assert_eq!(page.read(OWNER), 0);
        }
    }
}
