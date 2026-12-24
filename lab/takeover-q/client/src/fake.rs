//! Files and a thread in place of the CM5, for a host run of the whole program. The thread runs
//! the same observer as proc1.
use crate::nodes::{FAKE, LINK_LEN};
use crate::observer::{Bus, Observer};
use crate::shared::Shared;
use rp1_proto::{lab, link, shm, status, wake::mailbox};
use std::{
    fs::{self, File, OpenOptions},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

/// The number of a trial whose O leaves its last store out, and nobody makes it.
const FAULT: &str = "TAKEOVER_Q_FAULT";
pub fn loses_last_store(trial: u32) -> bool {
    std::env::var(FAULT).is_ok_and(|fault| fault == trial.to_string())
}

/// The block in `rp1:shm`, behind the lanes' region.
const BLOCK: usize = 0x1_0000;
const BLOCK_LEN: usize = 0x1_0000;
const LANES_OFFSET: u32 = 0x200;

pub struct Fake(PathBuf);
impl Fake {
    pub fn start(shared: &Shared) -> std::io::Result<Self> {
        let dir = Path::new("/dev/shm").join(format!("takeover-q-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let fake = Self(dir);
        let link = fake.page("link", LINK_LEN)?;
        let header = fake.page("header", shm::HEADER_REGION_SIZE)?;
        let shm = fake.page("shm", BLOCK + BLOCK_LEN)?;
        for (offset, value) in [
            (status::EPOCH, status::FIRST_EPOCH),
            (mailbox::BOOT_EPOCH, status::FIRST_EPOCH),
            (status::ABI, status::ABI_VALUE),
            (status::PLAT_PCIE, status::PLAT_PCIE_UP),
            (link::SHM_STATUS, link::SHM_READY),
            (link::SHM_GENERATION, 2),
        ] {
            link.set(offset, value);
        }
        header.set(12, 2);
        header.set(56, status::FIRST_EPOCH);
        shared.job.lanes.store(LANES_OFFSET, Relaxed);
        let offset = shm::HEADER_REGION_SIZE + BLOCK;
        shared.job.block_offset.store(offset as u32, Relaxed);
        shared.job.block_len.store(BLOCK_LEN as u32, Relaxed);
        std::thread::spawn(move || {
            let mut observer = Observer::new(Files { link, shm });
            loop {
                if let Err(why) = observer.step() {
                    eprintln!("fake RP1 parked: {why:?}");
                    return;
                }
                std::hint::spin_loop();
            }
        });
        // The new thread does not read the environment.
        unsafe { std::env::set_var(FAKE, &fake.0) };
        Ok(fake)
    }
    fn page(&self, name: &str, len: usize) -> std::io::Result<Words> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.0.join(name))?;
        file.set_len(len as u64)?;
        Words::map(&file, len)
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A mapping that stays until the process ends.
struct Words(*mut u32);
unsafe impl Send for Words {}
impl Words {
    fn map(file: &File, len: usize) -> std::io::Result<Self> {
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
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(base.cast()))
    }
    fn get(&self, offset: usize) -> u32 {
        unsafe { self.0.add(offset / 4).read_volatile() }
    }
    fn set(&self, offset: usize, value: u32) {
        unsafe { self.0.add(offset / 4).write_volatile(value) };
    }
}

struct Files {
    link: Words,
    shm: Words,
}
impl Bus for Files {
    fn pcie_up(&self) -> bool {
        self.link.get(status::PLAT_PCIE) == status::PLAT_PCIE_UP
    }
    fn now_us(&self) -> u32 {
        (crate::system::now_ns() / 1000) as u32
    }
    fn lab(&self, word: usize) -> u32 {
        self.link.get(lab::START + 4 * word)
    }
    fn set_lab(&mut self, word: usize, value: u32) {
        self.link.set(lab::START + 4 * word, value);
    }
    fn block(&self, item: usize) -> u32 {
        self.shm
            .get(BLOCK + if item == 0 { 0 } else { 4 + 4 * item })
    }
    fn barrier(&self) {
        rp1_proto::barrier();
    }
}
