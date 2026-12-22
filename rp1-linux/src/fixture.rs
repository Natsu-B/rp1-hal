//! Lab access below the shared-memory protocol: words of the link page, a core's doorbell
//! force and the `rp1:irq` interrupt count. Fixtures that command firmware through link SRAM
//! (the link-wake delivery fixture) use it; products have no use for it and cannot reach it.
use crate::{
    Access, Error, LINK_PAGE, Mapping, Result,
    live::{Identity, Scope},
    notify::{
        Doorbell,
        listener::{Listener, poll_flag_error, poll_until},
    },
    word_fits,
};
use rp1_proto::note::{self, LINK, LINK_WAKE, Note};
use std::{
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
    time::Instant,
};

fn open_link(access: Access, required: &[u16]) -> Result<(Rc<Mapping>, Identity)> {
    #[cfg(test)]
    let bytes = TEST_NOTE.with(|slot| slot.borrow().clone());
    #[cfg(not(test))]
    let bytes = std::fs::read(crate::NOTE)?;
    let note = Note::parse(&bytes)?;
    for &kind in required {
        note.get(kind).ok_or(note::Error::Missing { kind })?;
    }
    #[cfg(not(test))]
    let link = Mapping::link(access)?;
    #[cfg(test)]
    let link = TEST_LINK.with(|slot| {
        let _ = access;
        slot.borrow().clone().unwrap()
    });
    let id = Identity::check(&link, Scope::Startup, None)?;
    Ok((link, id))
}

/// `rp1:link`, mapped read-write without a lock, word by word.
pub struct LinkWords {
    link: Rc<Mapping>,
    id: Identity,
}

impl LinkWords {
    pub fn open() -> Result<Self> {
        let (link, id) = open_link(Access::Shared, &[LINK, LINK_WAKE])?;
        Ok(Self { link, id })
    }

    pub fn read(&self, offset: usize) -> Result<u32> {
        check_word(offset)?;
        Ok(self.link.read(offset))
    }

    pub fn write(&self, offset: usize, value: u32) -> Result<()> {
        check_word(offset)?;
        Identity::check(&self.link, Scope::Startup, Some(self.id.epoch))?;
        self.link.write(offset, value);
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
pub struct Force {
    doorbell: Doorbell,
    link: Rc<Mapping>,
    id: Identity,
}

impl Force {
    /// `core` 0 (proc0) or 1 (proc1), `pin` 0..=27.
    pub fn open(core: u8, pin: u8) -> Result<Self> {
        if core > 1 || pin > 27 {
            return Err(Error::setup(format!("no force for core {core} pin {pin}")));
        }
        let (link, id) = open_link(Access::ReadOnly, &[LINK_WAKE])?;
        Ok(Self {
            doorbell: Doorbell::open(core.into(), pin)?,
            link,
            id,
        })
    }

    /// Set the force and complete the write. RP1's handler clears it.
    pub fn ring(&self) -> Result<()> {
        Identity::check(&self.link, Scope::Startup, Some(self.id.epoch))?;
        self.doorbell.ring_flushed();
        Ok(())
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
        open_link(Access::ReadOnly, &[LINK_WAKE])?;
        Ok(Self(Listener::open()?))
    }

    /// Counts interrupts until `end`, enabling the interrupt after each one. `uio_pdrv_genirq`
    /// disables it in its handler; while it is disabled the kernel neither counts nor delivers
    /// a new interrupt, so a reader that never enables it sees one interrupt at most. Several
    /// interrupts between two reads count once. The deadline is checked before every read.
    /// A poll that reports an error flag (`POLLERR`, `POLLHUP`, `POLLNVAL`) is an error.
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

    /// Waits until a count is ready to read or `end`; true if one is ready, an error if the
    /// poll reports an error flag.
    fn readable(&self, end: Option<Instant>) -> Result<bool> {
        let mut fds = [libc::pollfd {
            fd: self.0.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        poll_until(&mut fds, end)?;
        let revents = fds[0].revents;
        // A failed poll is not a quiet vector, even when no count was read.
        if let Some(error) = poll_flag_error(revents) {
            return Err(error);
        }
        Ok(revents & libc::POLLIN != 0)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_NOTE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    static TEST_LINK: std::cell::RefCell<Option<Rc<Mapping>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
use crate::{
    link_wake::startup_tests::page,
    live::tests::{inject, listener_spy, no_effects, refusals, refused},
    notify::fake_doorbell,
    tests::{
        anon, note, note_without_link,
        trace::{self, Op},
    },
};

#[test]
fn open_refuses_before_any_store() {
    let irq = listener_spy();
    TEST_NOTE.replace(note_without_link());
    assert!(matches!(
        LinkWords::open(),
        Err(Error::Note(note::Error::Missing { kind: LINK }))
    ));
    TEST_NOTE.replace(note([None; 2], &[]));
    for result in [
        LinkWords::open().map(drop),
        Force::open(0, 26).map(drop),
        IrqEvents::open().map(drop),
    ] {
        assert!(matches!(
            result,
            Err(Error::Note(note::Error::Missing { kind: LINK_WAKE }))
        ));
    }
    assert_eq!(irq.metadata().unwrap().len(), 0);

    TEST_NOTE.replace(note([None; 2], &[("down", 1, false)]));
    for (offset, word, late, expected) in refusals(Scope::Startup) {
        if offset == rp1_proto::status::EPOCH && word == 4 && !late {
            continue; // A fresh open has no caller epoch.
        }
        for open in [
            || LinkWords::open().map(drop),
            || Force::open(0, 26).map(drop),
            || IrqEvents::open().map(drop),
        ] {
            let page = page();
            TEST_LINK.replace(Some(page.clone()));
            let irq = listener_spy();
            inject(&page, offset, word, late, None);
            refused(open(), &expected);
            no_effects(&irq);
        }
    }
    TEST_LINK.replace(Some(page()));
    let irq = listener_spy();
    IrqEvents::open().unwrap();
    assert_eq!(irq.metadata().unwrap().len(), 4);
}

#[test]
fn write_rechecks_epoch() {
    TEST_NOTE.replace(note([None; 2], &[("down", 1, false)]));
    let doorbell = anon(LINK_PAGE);
    let force = || fake_doorbell::with_page(doorbell.clone(), || Force::open(0, 26)).unwrap();
    for (offset, word, late, expected) in refusals(Scope::Startup) {
        for ring in [false, true] {
            let page = page();
            TEST_LINK.replace(Some(page.clone()));
            let words = LinkWords::open().unwrap();
            let force = force();
            let irq = listener_spy();
            inject(&page, offset, word, late, None);
            refused(
                if ring {
                    force.ring()
                } else {
                    words.write(0x24, 7)
                },
                &expected,
            );
            no_effects(&irq);
        }
    }
    let page = page();
    TEST_LINK.replace(Some(page.clone()));
    trace::start(None);
    LinkWords::open().unwrap().write(0x24, 7).unwrap();
    force().ring().unwrap();
    let writes: Vec<_> = trace::stop()
        .into_iter()
        .filter(|&(_, op, _)| op == Op::Write)
        .collect();
    assert_eq!(
        writes,
        [
            (page.ptr() as usize, Op::Write, 0x24),
            (doorbell.ptr() as usize, Op::Write, 0x2108)
        ]
    );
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

    /// A poll at the deadline that reports an error flag without `POLLIN` is a failure, not a
    /// quiet vector.
    #[test]
    fn a_failed_poll_at_the_deadline_is_an_error() {
        use std::{fs::File, os::fd::OwnedFd};
        // The write end of a pipe whose reader has gone polls as `POLLERR` only.
        let (reader, writer) = std::io::pipe().unwrap();
        let mut events = IrqEvents(Listener::enable(File::from(OwnedFd::from(writer))).unwrap());
        drop(reader);
        let result = events.count_until(Instant::now());
        let Err(Error::Io(error)) = result else {
            panic!("{result:?}");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
    }
}
