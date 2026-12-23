//! Raw access to `rp1:link`, for the lab stores that `rp1_linux` refuses: the owner word, a bad
//! request, and a LAB word while the epoch is odd.
use super::Result;
use rp1_proto::{
    LINK_PHYS, barrier, link,
    note::{LINK_WAKE, LinkWake, Note},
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

/// The `/sys/class/uio` entry named `rp1:<name>`.
pub fn uio(name: &str) -> Result<PathBuf> {
    let name = format!("rp1:{name}");
    for entry in fs::read_dir("/sys/class/uio")? {
        let path = entry?.path();
        if fs::read_to_string(path.join("name"))?.trim() == name {
            return Ok(path);
        }
    }
    Err(format!("missing UIO {name}").into())
}

pub fn link_wake() -> Result<LinkWake> {
    let bytes = fs::read(NOTE)?;
    let note = Note::parse(&bytes).map_err(|e| format!("note: {e:?}"))?;
    let record = note.get(LINK_WAKE).ok_or("the note has no LINK_WAKE")?;
    LinkWake::parse(record.value).map_err(|e| format!("LINK_WAKE: {e:?}").into())
}

pub struct Page {
    base: *mut u8,
    file: File,
}

impl Page {
    /// Map the link page and hold byte 0 of the node shared, as every client does.
    pub fn open() -> Result<Self> {
        let sys = uio(uio::LINK)?;
        for (field, want) in [("addr", LINK_PHYS), ("size", LEN as u64), ("offset", 0)] {
            let text = fs::read_to_string(sys.join("maps/map0").join(field))?;
            if u64::from_str_radix(text.trim().trim_start_matches("0x"), 16) != Ok(want) {
                return Err(format!("rp1:link {field} is {}", text.trim()).into());
            }
        }
        let dev = Path::new("/dev").join(sys.file_name().ok_or("invalid UIO path")?);
        Self::map(OpenOptions::new().read(true).write(true).open(dev)?)
    }

    fn map(file: File) -> Result<Self> {
        lock(&file, 0, libc::F_RDLCK)?;
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                LEN,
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
            base: base.cast(),
            file,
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

    /// Store and read back, which also drains the store to RP1.
    pub fn write(&self, offset: usize, value: u32) -> Result<()> {
        unsafe { self.word(offset).write_volatile(value) };
        barrier();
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
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.cast(), LEN) };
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
            ] {
                page.write(offset, value).unwrap();
            }
            fake
        }
        fn open(&self) -> Page {
            Page::map(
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
        assert_eq!(first.read(0x144), owner::DIRTY);
        assert!(second.claim_startup().is_err(), "byte 1 is held");
        drop(first);
        // The dead starter's word outlives its lock.
        assert!(second.claim_startup().is_err(), "the owner word is DIRTY");
        second.write(0x144, owner::CLEAN).unwrap();
        second.claim_startup().unwrap();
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
            assert_eq!(page.read(0x144), 0);
        }
    }
}
