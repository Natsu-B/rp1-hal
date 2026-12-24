//! OFD locks on rp1:link. Closing the last descriptor releases the byte.
use super::*;
use std::{fs::File, io};

pub(crate) use wake::owner::ENDPOINTS;
use wake::owner::{CLEAN, DIRTY, offset};
pub(super) use wake::owner::{LISTENER, STARTUP};

pub(crate) fn lock(file: &File, byte: usize) -> Result<()> {
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = if byte == 0 {
        libc::F_RDLCK
    } else {
        libc::F_WRLCK
    } as _;
    range.l_whence = libc::SEEK_SET as _;
    range.l_start = byte as _;
    range.l_len = 1;
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &range) } == -1 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::EAGAIN | libc::EACCES) => Error::Busy,
            _ => error.into(),
        });
    }
    Ok(())
}

/// Take `byte` exclusively until the returned file closes. It is a fresh open of the mapped inode,
/// not a dup of the mapping's descriptor, so a second holder in this process is refused too.
pub(crate) fn hold(page: &Mapping, byte: usize) -> Result<File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/proc/self/fd/{}", page._file.as_raw_fd()))?;
    lock(&file, byte)?;
    Ok(file)
}

pub(crate) struct Owner {
    _lock: File,
    page: Rc<Mapping>,
    epoch: BootEpoch,
    offset: usize,
    abandoned: Cell<bool>,
}

impl Owner {
    pub(crate) fn abandon(&self) {
        self.abandoned.set(true);
    }

    pub(super) fn acquire(page: &Rc<Mapping>, byte: usize, epoch: BootEpoch) -> Result<Self> {
        let file = hold(page, byte)?;
        let offset = offset(byte);
        let previous = live::read(page, offset)?;
        Identity::check(page, Scope::Startup, Some(epoch.word()))?;
        match previous {
            // DIRTY: the earlier holder ended without its cleanup. The lock shows that it is
            // gone, so its work is taken over.
            0 | CLEAN | DIRTY => {}
            _ => return Err(Error::setup("invalid link owner word")),
        }
        page.write(offset, DIRTY);
        if live::read(page, offset)? != DIRTY {
            return Err(Error::TakeoverUnproven);
        }
        Ok(Self {
            _lock: file,
            page: page.clone(),
            epoch,
            offset,
            abandoned: Cell::new(false),
        })
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // The startup force already had its BAR1 readback. Drain BAR2 before handoff.
        if !self.abandoned.get()
            && self.page.read(self.offset) == DIRTY
            && Identity::check(&self.page, Scope::Startup, Some(self.epoch.word())).is_ok()
        {
            self.page.write(self.offset, CLEAN);
            let _ = self.page.read(self.offset);
        }
    }
}
