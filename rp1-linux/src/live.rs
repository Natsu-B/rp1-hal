//! Live BAR2 identity. A status snapshot keeps the two epoch reads around its data.
use crate::{Error, Mapping, PeerDown, Result};
use rp1_proto::{barrier, link, status, wake::mailbox};

#[derive(Clone, Copy)]
pub(crate) enum Scope {
    Status,
    Startup,
}

impl Scope {
    fn unstable(self) -> Error {
        match self {
            Self::Status => Error::NoStatus,
            Self::Startup => Error::PeerDown(PeerDown::Restarted),
        }
    }
}

pub(crate) struct Identity {
    pub(crate) epoch: u32,
}

pub(crate) fn read(page: &Mapping, offset: usize) -> Result<u32> {
    match page.read(offset) {
        u32::MAX => Err(Error::PeerDown(PeerDown::LinkDown)),
        word => Ok(word),
    }
}

impl Identity {
    pub(crate) fn begin(page: &Mapping, scope: Scope) -> Result<Self> {
        let epoch = read(page, status::EPOCH)?;
        if epoch == 0 || epoch & 1 != 0 {
            return Err(scope.unstable());
        }
        barrier();
        let firmware = status::abi_version(read(page, status::ABI)?).ok_or(Error::NoStatus)?;
        if firmware != status::ABI_VERSION {
            return Err(Error::Abi { firmware });
        }
        Ok(Self { epoch })
    }

    pub(crate) fn finish(&self, page: &Mapping, scope: Scope) -> Result<()> {
        barrier();
        if read(page, status::EPOCH)? != self.epoch {
            return Err(scope.unstable());
        }
        Ok(())
    }

    pub(crate) fn check(page: &Mapping, scope: Scope, expected: Option<u32>) -> Result<Self> {
        let id = Self::begin(page, scope)?;
        if matches!(scope, Scope::Startup) {
            if read(page, mailbox::BOOT_EPOCH)? != id.epoch {
                return Err(Error::PeerDown(PeerDown::Restarted));
            }
            if read(page, link::SHM_STATUS)? == link::SHM_WINDOW_LOST {
                return Err(Error::PeerDown(PeerDown::LinkDown));
            }
        }
        id.finish(page, scope)?;
        if expected.is_some_and(|epoch| epoch != id.epoch) {
            return Err(Error::PeerDown(PeerDown::Restarted));
        }
        // An old handle must still report a restart, even on a coherent later boot.
        if matches!(scope, Scope::Startup) {
            id.require_first()?;
        }
        Ok(id)
    }

    pub(crate) fn require_first(&self) -> Result<()> {
        if self.epoch != status::FIRST_EPOCH {
            return Err(Error::TakeoverUnproven);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        notify::listener::TEST_IRQ,
        tests::trace::{self, Op},
    };
    use rp1_proto::shm::take_store_count;
    use std::{fs::File, rc::Rc};

    pub(crate) fn listener_spy() -> File {
        let irq = tempfile::tempfile().unwrap();
        TEST_IRQ.replace(Some(irq.try_clone().unwrap()));
        irq
    }

    // Offset, value, change after the first epoch read, public result.
    pub(crate) fn refusals(scope: Scope) -> Vec<(usize, u32, bool, Error)> {
        let lost = || Error::PeerDown(PeerDown::LinkDown);
        let unstable = || match scope {
            Scope::Status => Error::NoStatus,
            Scope::Startup => Error::PeerDown(PeerDown::Restarted),
        };
        let mut cases = vec![
            (status::EPOCH, u32::MAX, false, lost()),
            (status::EPOCH, 0, false, unstable()),
            (status::EPOCH, 3, false, unstable()),
            (status::ABI, u32::MAX, false, lost()),
            (status::ABI, 0, false, Error::NoStatus),
            (
                status::ABI,
                status::abi_value(0x104),
                false,
                Error::Abi { firmware: 0x104 },
            ),
            (
                status::ABI,
                status::abi_value(3),
                false,
                Error::Abi { firmware: 3 },
            ),
            (status::EPOCH, 4, true, unstable()),
            (status::EPOCH, u32::MAX, true, lost()),
        ];
        if matches!(scope, Scope::Startup) {
            cases.extend([
                (mailbox::BOOT_EPOCH, u32::MAX, false, lost()),
                (mailbox::BOOT_EPOCH, 0, false, unstable()),
                (mailbox::BOOT_EPOCH, 4, false, unstable()),
                (link::SHM_STATUS, u32::MAX, false, lost()),
                (link::SHM_STATUS, link::SHM_WINDOW_LOST, false, lost()),
                // A new, internally consistent boot disagrees only with the caller.
                (status::EPOCH, 4, false, unstable()),
            ]);
        }
        cases
    }

    // The fake peer changes the page just before the selected check, or between
    // its epoch samples. Its stores are outside the client's trace.
    pub(crate) fn inject(
        page: &Rc<Mapping>,
        offset: usize,
        word: u32,
        late: bool,
        after: Option<usize>,
    ) {
        let page = page.clone();
        let change = move |page: &Mapping| {
            page.write(offset, word);
            if !late && offset == status::EPOCH && word == 4 {
                page.write(mailbox::BOOT_EPOCH, word);
            }
        };
        if after.is_none() && !late {
            change(&page);
        }
        let mut active = after.is_none();
        let mut previous = None;
        trace::start(Some(Box::new(move |(_, op, at)| {
            if op == Op::Read {
                // Last startup_result read after arm, or request readback after commit.
                let boundary = match at {
                    link::SHM_STATUS => {
                        previous == Some(status::BLOCKS[1] + status::STATE)
                            && page.read(mailbox::WAIT) == 1
                    }
                    link::SHM_REQUEST => previous == Some(link::SHM_REQUEST),
                    _ => false,
                };
                if !active && after == Some(at) && boundary {
                    active = true;
                    if !late {
                        change(&page);
                    }
                } else if active && late && at == status::EPOCH {
                    change(&page);
                }
            }
            previous = Some(at);
        })));
        take_store_count();
    }

    pub(crate) fn refused<T>(result: Result<T>, expected: &Error) {
        let error = result.err().expect("identity accepted");
        match (&error, expected) {
            (Error::PeerDown(a), Error::PeerDown(b)) if a == b => {}
            (Error::Abi { firmware: a }, Error::Abi { firmware: b }) if a == b => {}
            (Error::NoStatus, Error::NoStatus)
            | (Error::TakeoverUnproven, Error::TakeoverUnproven) => {}
            _ => panic!("expected {expected:?}, got {error:?}"),
        }
    }

    pub(crate) fn no_effects(irq: &File) -> Vec<trace::Access> {
        let log = trace::stop();
        assert!(log.iter().all(|&(_, op, _)| op == Op::Read), "{log:?}");
        assert_eq!(take_store_count(), 0);
        assert_eq!(irq.metadata().unwrap().len(), 0);
        log
    }
}

#[test]
fn refusals_before_any_store() {
    use self::tests::*;
    use crate::{
        LINK_PAGE, Monitor,
        link_wake::startup_tests::{page, profile},
        notify::fake_doorbell,
        tests::{
            anon, firmware, new_session, note,
            trace::{self, Op},
        },
    };
    use rp1_proto::shm::take_store_count;
    use std::time::{Duration, Instant};
    for (offset, word, late, expected) in refusals(Scope::Status) {
        let page = page();
        let monitor = Monitor::from_parts(page.clone(), [None; 2], false);
        let irq = listener_spy();
        inject(&page, offset, word, late, None);
        refused(monitor.status(), &expected);
        let log = no_effects(&irq);
        assert!(!log.iter().any(|&(_, _, at)| at == mailbox::BOOT_EPOCH));
        if late {
            assert_eq!(log[log.len() - 2].2, status::PLAT_SCMI);
            assert_eq!(log.last().unwrap().2, status::EPOCH);
        }
    }

    for after in [None, Some(link::SHM_STATUS), Some(link::SHM_REQUEST)] {
        for (offset, word, late, expected) in refusals(Scope::Startup) {
            let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
            fw.link = page();
            let profile = profile();
            if after.is_none() && offset == status::EPOCH && word == 4 && !late {
                // Cache boot 2 without arming. The retry must check it before enabling.
                let first = listener_spy();
                trace::start(None);
                assert!(matches!(
                    profile.ready(&fw, Instant::now(), crate::Wait::Irq),
                    Err(Error::Timeout)
                ));
                let reads: Vec<_> = trace::stop()
                    .into_iter()
                    .take(5)
                    .map(|(_, _, at)| at)
                    .collect();
                assert_eq!(
                    reads,
                    [
                        status::EPOCH,
                        status::ABI,
                        mailbox::BOOT_EPOCH,
                        link::SHM_STATUS,
                        status::EPOCH
                    ]
                );
                assert_eq!(first.metadata().unwrap().len(), 0);
            }
            let irq = listener_spy();
            inject(&fw.link, offset, word, late, after);
            let result = fake_doorbell::with_page(anon(LINK_PAGE), || {
                profile.ready(
                    &fw,
                    Instant::now() + Duration::from_secs(1),
                    crate::Wait::Irq,
                )
            });
            refused(result, &expected);
            if after.is_none() {
                no_effects(&irq);
            } else {
                let writes: Vec<_> = trace::stop()
                    .into_iter()
                    .filter_map(|(_, op, at)| (op == Op::Write).then_some(at))
                    .collect();
                use rp1_proto::wake::owner::{LISTENER, STARTUP, offset};
                let mut expected = vec![offset(STARTUP), offset(LISTENER)];
                if after == Some(link::SHM_REQUEST) {
                    expected.push(link::SHM_REQUEST);
                }
                assert_eq!(writes, expected);
                assert_eq!(irq.metadata().unwrap().len(), 4);
                assert_eq!(take_store_count(), 1, "only the arm");
                assert_eq!(fw.link.read(mailbox::WAIT), 1);
            }
        }
    }

    // Reject-ring slot initialization also uses the raw store path.
    let session = new_session();
    let fw = firmware(note([None; 2], &[("down", 1, false)]), Some(session));
    let irq = listener_spy();
    inject(&fw.link, mailbox::BOOT_EPOCH, 4, false, None);
    refused(
        fw.ring_tx::<u32>("down"),
        &Error::PeerDown(PeerDown::Restarted),
    );
    no_effects(&irq);
    fw.link.write(mailbox::BOOT_EPOCH, 2);
    let region = fw.region::<u32>("down").unwrap();
    fw.attach_tx::<u32>(region, anon(65536), fw.session().unwrap(), false, false)
        .unwrap();
    assert_eq!(take_store_count(), 4);
}

#[test]
fn invalid_identity_prevents_session_cleanup() {
    assert!(Error::Abi { firmware: 2 }.invalidates_session());
    assert!(Error::NoStatus.invalidates_session());
}

#[test]
fn later_incarnation_allows_status_but_neither_start_nor_join() {
    use self::tests::*;
    use crate::{
        Monitor,
        link_wake::startup_tests::{page, profile},
        tests::{firmware, note},
    };
    for status in [0, link::SHM_READY] {
        for (epoch, boot) in [(3, 2), (4, 2), (4, 4)] {
            let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
            fw.link = page();
            fw.link.write(link::SHM_STATUS, status);
            let previous = profile();
            previous.remember_epoch(&fw.link);
            fw.link.write(status::EPOCH, epoch);
            fw.link.write(mailbox::BOOT_EPOCH, boot);
            let fresh = profile();
            fresh.remember_epoch(&fw.link);
            let irq = listener_spy();
            crate::tests::trace::start(None);
            rp1_proto::shm::take_store_count();
            if epoch == 4 {
                let monitor = Monitor::from_parts(fw.link.clone(), [None; 2], false);
                assert_eq!(monitor.status().unwrap().epoch, 4);
            }
            let end = std::time::Instant::now();
            refused(
                previous.ready(&fw, end, crate::Wait::Irq),
                &Error::PeerDown(PeerDown::Restarted),
            );
            let expected = if epoch == boot {
                Error::TakeoverUnproven
            } else {
                Error::PeerDown(PeerDown::Restarted)
            };
            refused(fresh.ready(&fw, end, crate::Wait::Irq), &expected);
            no_effects(&irq);
        }
    }
}
