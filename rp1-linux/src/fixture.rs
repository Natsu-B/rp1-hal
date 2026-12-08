//! Lab access below the shared-memory protocol: words of the link page, a core's doorbell
//! force and the `rp1:irq` interrupt count. Fixtures that command firmware through link SRAM
//! (the link-wake delivery fixture) use it; products have no use for it and cannot reach it.
use crate::{
    Access, Error, LINK_PAGE, Mapping, Result,
    notify::{
        Doorbell,
        listener::{Listener, poll_until},
    },
    word_fits,
};
use std::{
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
    time::Instant,
};

/// `rp1:link`, mapped read-write without a lock, word by word.
pub struct LinkWords(Rc<Mapping>);

impl LinkWords {
    pub fn open() -> Result<Self> {
        Ok(Self(Mapping::link(Access::Shared)?))
    }

    pub fn read(&self, offset: usize) -> Result<u32> {
        check_word(offset)?;
        Ok(self.0.read(offset))
    }

    pub fn write(&self, offset: usize, value: u32) -> Result<()> {
        check_word(offset)?;
        self.0.write(offset, value);
        Ok(())
    }
}

/// An aligned word inside the link page.
fn check_word(offset: usize) -> Result<()> {
    if word_fits(offset, LINK_PAGE) {
        Ok(())
    } else {
        Err(Error::setup(format!(
            "link word {offset:#x} is unaligned or outside the page"
        )))
    }
}

/// The force bit of one IO_BANK0 pin in one core's `PROCn_INTF`, as the link's doorbells
/// use it.
pub struct Force(Doorbell);

impl Force {
    /// `core` 0 (proc0) or 1 (proc1), `pin` 0..=27.
    pub fn open(core: u8, pin: u8) -> Result<Self> {
        if core > 1 || pin > 27 {
            return Err(Error::setup(format!("no force for core {core} pin {pin}")));
        }
        Ok(Self(Doorbell::open(core.into(), pin)?))
    }

    /// Set the force and complete the write. RP1's handler clears it.
    pub fn ring(&self) {
        self.0.ring_flushed();
    }
}

/// The `rp1:irq` UIO interrupt, held exclusively. Opening it baselines the event count, so an
/// event the kernel published before the open is not reported, and enables the interrupt, so an
/// interrupt the kernel kept pending while it was disabled becomes eligible for delivery.
pub struct IrqEvents(Listener);

/// Interrupts counted until a deadline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Count {
    /// Counts read, each followed by enabling the interrupt again.
    pub events: u32,
    /// A count was ready to read at the deadline and was left unread. An interrupt that the
    /// kernel has taken but not yet published is not seen here.
    pub ready_at_deadline: bool,
}

impl IrqEvents {
    pub fn open() -> Result<Self> {
        Ok(Self(Listener::open()?))
    }

    /// Counts interrupts until `end`, enabling the interrupt after each one. `uio_pdrv_genirq`
    /// disables it in its handler; while it is disabled the kernel neither counts nor delivers
    /// a new interrupt, so a reader that never enables it sees one interrupt at most. Several
    /// interrupts between two reads count once. The deadline is checked before every read.
    pub fn count_until(&mut self, end: Instant) -> Result<Count> {
        let mut count = Count::default();
        loop {
            if Instant::now() >= end {
                count.ready_at_deadline = self.readable(Some(Instant::now()))?;
                return Ok(count);
            }
            if self.0.intake()? {
                count.events += 1;
            } else {
                self.readable(Some(end))?;
            }
        }
    }

    /// Waits until a count is ready to read or `end`; true if one is ready.
    fn readable(&self, end: Option<Instant>) -> Result<bool> {
        let mut fds = [libc::pollfd {
            fd: self.0.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        poll_until(&mut fds, end)?;
        Ok(fds[0].revents & libc::POLLIN != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_words_stay_aligned_and_inside_the_page() {
        assert!(check_word(0x2c).is_ok());
        assert!(check_word(LINK_PAGE - 4).is_ok());
        assert!(check_word(0x2e).is_err());
        assert!(check_word(LINK_PAGE).is_err());
        assert!(check_word(usize::MAX - 3).is_err());
    }
}
