use super::*;
use crate::tests::anon;
use rp1_proto::status;
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    time::Duration,
};

fn listener() -> (Listener, UnixStream) {
    let (client, mut peer) = UnixStream::pair().unwrap();
    client.set_nonblocking(true).unwrap();
    let listener = Listener::enable(File::from(OwnedFd::from(client))).unwrap();
    let mut word = [0; 4];
    peer.read_exact(&mut word).unwrap();
    assert_eq!(u32::from_ne_bytes(word), 1);
    (listener, peer)
}

pub(crate) fn profile() -> Profile {
    Profile::open(LinkWake {
        startup_doorbell: Some(26),
        owner: 1,
        required_caps: REQUIRED,
        offered_caps: wake::IRQ_STARTUP_CAPS,
    })
    .unwrap()
}

pub(crate) fn page() -> Rc<Mapping> {
    let page = anon(crate::LINK_PAGE);
    page.write(status::ABI, status::ABI_VALUE);
    page.write(status::EPOCH, 2);
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_UP);
    page.write(mailbox::BOOT_EPOCH, 2);
    page.write(mailbox::OFFERED_CAPS, wake::IRQ_STARTUP_CAPS);
    page
}

fn ready(page: &Mapping) {
    page.write(mailbox::RESULT_SEQ, mailbox::FIRST_REQUEST);
    page.write(mailbox::ACCEPTED_CAPS, wake::IRQ_STARTUP_CAPS);
    page.write(link::SHM_GENERATION, 2);
    page.write(link::SHM_STATUS, link::SHM_READY);
}

fn startup(profile: &Profile, page: &Mapping, listener: &Listener) -> Result<(wake::Session, u32)> {
    profile.startup(
        page,
        profile.startup_epoch(page)?,
        listener,
        Instant::now() + Duration::from_millis(50),
        |pin| {
            assert_eq!(pin, 26);
            Ok(Doorbell::new(anon(crate::LINK_PAGE), 0, pin))
        },
    )
}

#[test]
fn startup_arms_before_force_recovers_inherited_request_and_reopens_ready() {
    for inherited in [false, true] {
        let page = page();
        if inherited {
            page.write(mailbox::REQUEST_EPOCH, 2);
            page.write(mailbox::REQUEST_SEQ, mailbox::FIRST_REQUEST);
            page.write(mailbox::REQUIRED_CAPS, wake::IRQ_STARTUP_CAPS);
            page.write(link::SHM_REQUEST, mailbox::REQUEST_OPCODE);
            page.write(mailbox::WAIT, 1);
        }
        let expect_arm = if inherited { 3 } else { 1 };
        let irq = crate::live::tests::listener_spy();
        let listener = Listener::open().unwrap();
        assert_eq!(irq.metadata().unwrap().len(), 4);
        proto::shm::take_store_count();
        let profile = profile();
        let at_force = page.clone();
        crate::notify::fake_doorbell::hook(move || {
            assert_eq!(at_force.read(mailbox::WAIT), expect_arm);
            assert_eq!(at_force.read(mailbox::REQUEST_EPOCH), 2);
            assert_eq!(at_force.read(mailbox::REQUEST_SEQ), mailbox::FIRST_REQUEST);
            assert_eq!(
                at_force.read(mailbox::REQUIRED_CAPS),
                wake::IRQ_STARTUP_CAPS
            );
            assert_eq!(at_force.read(link::SHM_REQUEST), mailbox::REQUEST_OPCODE);
            at_force.write(mailbox::SEQ, expect_arm);
            ready(&at_force);
        });
        assert_eq!(
            startup(&profile, &page, &listener).unwrap().0.generation(),
            2
        );
        assert_eq!(proto::shm::take_store_count(), 3, "arm, ACK, cancel");
        assert_eq!(page.read(mailbox::ACK), expect_arm);
        assert_eq!(page.read(mailbox::WAIT), expect_arm + 1);
        crate::notify::fake_doorbell::clear_hook();
        crate::notify::fake_doorbell::hook(|| panic!("reopen rings after Ready"));
        let (second, _peer) = self::listener();
        assert_eq!(startup(&profile, &page, &second).unwrap().0.generation(), 2);
        assert_eq!(page.read(mailbox::WAIT), expect_arm + 1);
        crate::notify::fake_doorbell::clear_hook();
    }
}

#[test]
fn stale_boot_cannot_ack_cancel_or_force_on_reopen() {
    let page = page();
    let (listener, _peer) = listener();
    let profile = profile();
    let at_force = page.clone();
    crate::notify::fake_doorbell::hook(move || {
        // The runtime changes EPOCH before clearing the old mailbox.
        at_force.write(status::EPOCH, 3);
        at_force.write(mailbox::WAIT, 7);
        at_force.write(mailbox::SEQ, 1);
        at_force.write(mailbox::ACK, 5);
    });
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::PeerDown(PeerDown::Restarted))
    ));
    assert_eq!(page.read(mailbox::ACK), 5);
    assert_eq!(page.read(mailbox::WAIT), 7);
    page.write(status::EPOCH, 4);
    page.write(mailbox::BOOT_EPOCH, 4);
    crate::notify::fake_doorbell::clear_hook();
    crate::notify::fake_doorbell::hook(|| panic!("stale profile rang a new boot"));
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::PeerDown(PeerDown::Restarted))
    ));
    assert_eq!(page.read(mailbox::REQUEST_EPOCH), 2);
}

#[test]
fn startup_replaces_a_request_left_by_a_previous_boot() {
    let page = page();
    page.write(mailbox::REQUEST_EPOCH, 4);
    page.write(mailbox::REQUEST_SEQ, 42);
    page.write(mailbox::REQUIRED_CAPS, wake::CREDIT_WAKE);
    page.write(link::SHM_REQUEST, mailbox::REQUEST_OPCODE);
    let (listener, _peer) = listener();
    let at_force = page.clone();
    crate::notify::fake_doorbell::hook(move || {
        assert_eq!(at_force.read(mailbox::REQUEST_EPOCH), 2);
        assert_eq!(at_force.read(mailbox::REQUEST_SEQ), mailbox::FIRST_REQUEST);
        assert_eq!(
            at_force.read(mailbox::REQUIRED_CAPS),
            wake::IRQ_STARTUP_CAPS
        );
        assert_eq!(at_force.read(link::SHM_REQUEST), mailbox::REQUEST_OPCODE);
        at_force.write(mailbox::SEQ, 1);
        ready(&at_force);
    });
    assert_eq!(
        startup(&profile(), &page, &listener)
            .unwrap()
            .0
            .generation(),
        2
    );
    assert_eq!(page.read(mailbox::ACK), 1);
}

#[test]
fn unadvertised_window_reports_restart_before_arming() {
    let page = page();
    let (listener, _peer) = listener();
    for word in [0, 3] {
        page.write(mailbox::BOOT_EPOCH, word);
        assert!(matches!(
            startup(&self::profile(), &page, &listener),
            Err(Error::PeerDown(PeerDown::Restarted))
        ));
        assert_eq!(page.read(mailbox::WAIT), 0);
    }
}

#[test]
fn startup_names_another_live_abi_before_arming() {
    let page = page();
    let (listener, _peer) = listener();
    page.write(status::ABI, status::abi_value(2));
    assert!(matches!(
        startup(&profile(), &page, &listener),
        Err(Error::Abi { firmware: 2 })
    ));
    assert_eq!(page.read(mailbox::WAIT), 0);
}

#[test]
fn startup_rejects_capability_mismatch_and_prioritizes_window_loss() {
    let page = page();
    let (listener, _peer) = listener();
    let profile = profile();
    crate::notify::fake_doorbell::hook(|| panic!("unsupported request rang the doorbell"));
    page.write(mailbox::OFFERED_CAPS, wake::IRQ_RPC_CAPS);
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::Unsupported)
    ));
    assert_eq!(page.read(mailbox::WAIT), 0);
    page.write(mailbox::OFFERED_CAPS, wake::IRQ_STARTUP_CAPS);
    page.write(mailbox::RESULT_SEQ, mailbox::FIRST_REQUEST);
    page.write(link::SHM_STATUS, StartupError::Initialization as u32);
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::Startup(StartupError::Initialization))
    ));
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_LOST);
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::PeerDown(PeerDown::LinkDown))
    ));
}

#[test]
fn deadline_intakes_the_final_count_before_classifying_late_completion() {
    for count in [false, true] {
        let (listener, mut peer) = listener();
        if count {
            peer.write_all(&1u32.to_ne_bytes()).unwrap();
        }
        let end = Instant::now();
        let mut checks = 0;
        let result = wait_startup(&listener, end, || {
            checks += 1;
            Ok((checks == 2).then_some(23))
        });
        assert_eq!(checks, 2);
        if count {
            assert_eq!(result.unwrap(), 23);
        } else {
            assert!(matches!(result, Err(Error::NotifyLost)));
        }
    }
}

/// proc0 never publishes a result when its PERSTn detector is off, so Linux must not wait
/// for one. Initializing can still become Up, and a link that is already Ready keeps running.
#[test]
fn startup_reports_a_detector_off_platform_without_waiting() {
    let page = page();
    let (listener, _peer) = listener();
    let profile = profile();
    crate::notify::fake_doorbell::hook(|| panic!("a refused platform rang the doorbell"));
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_DETECTOR_OFF | 1 << 8);
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::Startup(StartupError::Initialization))
    ));
    assert_eq!(page.read(link::SHM_REQUEST), 0);
    crate::notify::fake_doorbell::clear_hook();
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_INITIALIZING);
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::Timeout)
    ));

    let page = self::page();
    let ready_page = page.clone();
    crate::notify::fake_doorbell::hook(move || {
        ready_page.write(mailbox::SEQ, 1);
        ready(&ready_page);
    });
    startup(&profile, &page, &listener).unwrap();
    crate::notify::fake_doorbell::clear_hook();
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_DETECTOR_OFF | 1 << 8);
    let (second, _peer) = self::listener();
    assert_eq!(startup(&profile, &page, &second).unwrap().0.generation(), 2);
}

/// proc0 commits a rejection and then panics while Linux waits: the rejection wins over the
/// terminal state. A terminal core with no rejection of this request stays `PeerDown`.
#[test]
fn a_committed_rejection_wins_over_a_later_terminal_state() {
    let panic = |page: &Mapping| {
        let block = status::BLOCKS[0];
        page.write(block + status::REASON, 3);
        page.write(block + status::STATE, status::CoreState::Panicked.word());
    };
    let page = page();
    let (listener, _peer) = listener();
    let profile = profile();
    let at_force = page.clone();
    crate::notify::fake_doorbell::hook(move || {
        at_force.write(mailbox::RESULT_SEQ, mailbox::FIRST_REQUEST);
        at_force.write(link::SHM_STATUS, StartupError::Initialization as u32);
        panic(&at_force);
    });
    assert!(matches!(
        startup(&profile, &page, &listener),
        Err(Error::Startup(StartupError::Initialization))
    ));
    crate::notify::fake_doorbell::clear_hook();

    let page = self::page();
    let (listener, _peer) = self::listener();
    let at_force = page.clone();
    crate::notify::fake_doorbell::hook(move || panic(&at_force));
    assert!(matches!(
        startup(&self::profile(), &page, &listener),
        Err(Error::PeerDown(PeerDown::Terminal { core: 0, .. }))
    ));
    crate::notify::fake_doorbell::clear_hook();
}

/// Each result RP1 can publish before the doorbell maps to one error, carrying what RP1
/// published when it is outside the protocol.
#[test]
fn each_startup_result_has_its_own_error() {
    const FIRST: u32 = mailbox::FIRST_REQUEST;
    let run = |profile: Profile, status: u32, seq: u32, accepted: u32, requested: u32| {
        let page = page();
        let (listener, _peer) = listener();
        ready(&page);
        page.write(link::SHM_STATUS, status);
        page.write(mailbox::RESULT_SEQ, seq);
        page.write(mailbox::ACCEPTED_CAPS, accepted);
        page.write(mailbox::REQUIRED_CAPS, requested);
        startup(&profile, &page, &listener)
    };
    let caps = wake::IRQ_STARTUP_CAPS;
    let ok = run(profile(), link::SHM_READY, FIRST, caps, caps);
    assert_eq!(ok.unwrap().1, caps);
    for (status, seq, accepted, requested, expected) in [
        (
            0x77,
            FIRST,
            caps,
            caps,
            Protocol::Status {
                status: 0x77,
                seq: FIRST,
            },
        ),
        (
            StartupError::Initialization as u32,
            FIRST + 1,
            caps,
            caps,
            Protocol::Status {
                status: StartupError::Initialization as u32,
                seq: FIRST + 1,
            },
        ),
        (
            link::SHM_READY,
            FIRST + 1,
            caps,
            caps,
            Protocol::Sequence {
                seq: FIRST + 1,
                expected: FIRST,
            },
        ),
        (
            link::SHM_READY,
            FIRST,
            wake::LATCHED_WAKE,
            caps,
            Protocol::InvalidAcceptance {
                accepted: wake::LATCHED_WAKE,
                expected: caps,
            },
        ),
        (
            link::SHM_READY,
            FIRST,
            caps | wake::CREDIT_WAKE,
            caps,
            Protocol::InvalidAcceptance {
                accepted: caps | wake::CREDIT_WAKE,
                expected: caps,
            },
        ),
        // A retained request whose stored mask (REQUIRED) differs from the one this profile
        // derives (`caps`): an invalid acceptance names the derived mask, a valid one that
        // differs from the stored word names the stored word.
        (
            link::SHM_READY,
            FIRST,
            wake::LATCHED_WAKE,
            REQUIRED,
            Protocol::InvalidAcceptance {
                accepted: wake::LATCHED_WAKE,
                expected: caps,
            },
        ),
        (
            link::SHM_READY,
            FIRST,
            caps,
            REQUIRED,
            Protocol::AcceptanceMismatch {
                accepted: caps,
                required: REQUIRED,
            },
        ),
    ] {
        let result = run(profile(), status, seq, accepted, requested);
        assert!(
            matches!(result, Err(Error::Protocol(p)) if p == expected),
            "{expected:?}: {result:?}"
        );
    }
    for (status, check) in [
        (
            StartupError::Unsupported,
            (|r| matches!(r, Err(Error::Unsupported))) as fn(&Result<_>) -> bool,
        ),
        (StartupError::Timeout, |r| matches!(r, Err(Error::Timeout))),
        (StartupError::InvalidRequest, |r| {
            matches!(r, Err(Error::Startup(StartupError::InvalidRequest)))
        }),
        (StartupError::Initialization, |r| {
            matches!(r, Err(Error::Startup(StartupError::Initialization)))
        }),
    ] {
        let result = run(profile(), status as u32, FIRST, 0, 0);
        assert!(check(&result), "{status:?}: {result:?}");
    }
    // A request for a capability the firmware does not offer is this side's, not RP1's.
    let greedy = Profile::open(LinkWake {
        startup_doorbell: Some(26),
        owner: 1,
        required_caps: REQUIRED | wake::CREDIT_WAKE,
        offered_caps: wake::IRQ_STARTUP_CAPS,
    })
    .unwrap();
    let result = run(greedy, link::SHM_READY, FIRST, caps, caps);
    assert!(matches!(result, Err(Error::Unsupported)), "{result:?}");
}

/// Even a single unreadable reply word invalidates the ticket before ACK or cancel.
#[test]
fn a_link_lost_during_startup_leaves_the_mailbox_ticket_alone() {
    use crate::tests::trace::{self, Op};

    for (offset, terminal) in [
        (status::BLOCKS[0] + status::STATE, false),
        (link::SHM_STATUS, false),
        (mailbox::RESULT_SEQ, false),
        (mailbox::ACCEPTED_CAPS, false),
        (link::SHM_GENERATION, false),
        (link::SHM_STATUS, true),
        (mailbox::RESULT_SEQ, true),
    ] {
        let page = page();
        let (listener, _peer) = listener();
        let at_force = page.clone();
        crate::notify::fake_doorbell::hook(move || {
            at_force.write(mailbox::SEQ, 1);
            ready(&at_force);
            if terminal {
                at_force.write(
                    status::BLOCKS[0] + status::STATE,
                    status::CoreState::Panicked.word(),
                );
            }
            if offset != link::SHM_STATUS {
                at_force.write(offset, u32::MAX);
            }
        });
        // Lose only the result status sample, after the peer check has seen Ready.
        let peer = page.clone();
        let last_check = if terminal {
            status::BLOCKS[0] + status::REASON
        } else {
            status::BLOCKS[1] + status::STATE
        };
        trace::start(Some(Box::new(move |(_, op, at)| {
            if offset == link::SHM_STATUS && op == Op::Read && peer.read(mailbox::SEQ) == 1 {
                if at == last_check {
                    peer.write(offset, u32::MAX);
                } else if at == offset {
                    peer.write(offset, link::SHM_READY);
                }
            }
        })));
        let result = startup(&profile(), &page, &listener);
        trace::stop();
        crate::notify::fake_doorbell::clear_hook();
        assert!(
            matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))),
            "{offset:#x} terminal={terminal}: {result:?}"
        );
        assert_eq!(page.read(mailbox::WAIT), 1, "cancelled after LinkDown");
        assert_eq!(page.read(mailbox::ACK), 0);
    }
}

#[test]
fn lost_request_readback_leaves_the_ticket_armed_without_a_kick() {
    use crate::tests::trace::{self, Op};

    let page = page();
    let (listener, _peer) = listener();
    let peer = page.clone();
    proto::shm::take_store_count();
    trace::start(Some(Box::new(move |(_, op, at)| {
        if op == Op::Write && at == link::SHM_REQUEST {
            peer.write(at, u32::MAX);
        }
    })));
    crate::notify::fake_doorbell::hook(|| panic!("kick after lost request readback"));
    let result = startup(&profile(), &page, &listener);
    trace::stop();
    crate::notify::fake_doorbell::clear_hook();
    assert!(matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))));
    assert_eq!(page.read(mailbox::WAIT), 1);
    assert_eq!(page.read(mailbox::ACK), 0);
    assert_eq!(proto::shm::take_store_count(), 1, "only the arm");
}

fn lost_without_stores<T>(run: impl FnOnce() -> Result<T>) {
    use crate::tests::trace::{self, Op};
    proto::shm::take_store_count();
    trace::start(None);
    let result = run();
    let accesses = trace::stop();
    assert!(matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))));
    assert!(accesses.iter().all(|(_, op, _)| *op == Op::Read));
    assert_eq!(proto::shm::take_store_count(), 0);
}

fn lost_request_word(offset: usize) {
    let page = page();
    page.write(link::SHM_REQUEST, mailbox::REQUEST_OPCODE);
    page.write(mailbox::REQUEST_EPOCH, 2);
    page.write(offset, u32::MAX);
    let request = Request {
        epoch: 2,
        seq: mailbox::FIRST_REQUEST,
        required_caps: REQUIRED,
    };
    let bell = Doorbell::new(anon(crate::LINK_PAGE), 0, 26);
    lost_without_stores(|| Profile::publish_request(&page, request, wake::IRQ_STARTUP_CAPS, &bell));
}

#[test]
fn lost_request_epoch() {
    lost_request_word(mailbox::REQUEST_EPOCH);
}

#[test]
fn lost_request_seq() {
    lost_request_word(mailbox::REQUEST_SEQ);
}

#[test]
fn lost_offered_caps() {
    let page = page();
    page.write(mailbox::OFFERED_CAPS, u32::MAX);
    let (listener, _peer) = listener();
    lost_without_stores(|| startup(&profile(), &page, &listener));
}

#[test]
fn lost_required_caps() {
    let page = page();
    ready(&page);
    page.write(mailbox::REQUIRED_CAPS, u32::MAX);
    let (listener, _peer) = listener();
    lost_without_stores(|| startup(&profile(), &page, &listener));
}

#[test]
fn lost_at_startup_waiter() {
    let page = page();
    let (listener, _peer) = listener();
    lost_without_stores(|| {
        profile().startup(
            &page,
            BootEpoch::new(2)?,
            &listener,
            Instant::now() + Duration::from_secs(1),
            |pin| {
                crate::tests::trace::paused(|| page.write(link::SHM_STATUS, u32::MAX));
                Ok(Doorbell::new(anon(crate::LINK_PAGE), 0, pin))
            },
        )
    });
}

#[test]
fn lost_at_session_waiter() {
    let page = page();
    page.write(link::SHM_STATUS, link::SHM_WINDOW_LOST);
    let (listener, _peer) = listener();
    lost_without_stores(|| {
        WakeSession::new(
            Rc::new(listener),
            &page,
            wake::Session::new(2, 2)?,
            REQUIRED,
        )
    });
}

#[test]
fn lost_generation_at_open() {
    use sha2::{Digest, Sha256};
    let page = page();
    let (listener, _peer) = listener();
    let map = anon(proto::shm::HEADER_REGION_SIZE);
    let init =
        unsafe { proto::shm::HeaderInit::begin(map.ptr(), BootEpoch::new(2).unwrap()) }.unwrap();
    let scope = unsafe {
        init.publish(
            page.ptr(),
            &[],
            &Sha256::digest([]).into(),
            0,
            REQUIRED,
            || Ok(()),
        )
    }
    .unwrap();
    crate::TEST_HEADER.replace(Some(map));
    page.write(link::SHM_GENERATION, u32::MAX);
    let area = proto::note::ShmArea {
        size: 1 << 20,
        handoff: proto::HANDOFF,
        sram_end: 0,
        phys: 0,
    };
    lost_without_stores(|| Session::open(&[], 0, &area, &page, scope, REQUIRED, Rc::new(listener)));
}

#[test]
fn startup_without_endpoint_routes_kicks_proc0() {
    use crate::{
        notify::fake_doorbell,
        tests::{firmware, note},
    };
    let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
    fw.link = page();
    let bank = anon(crate::LINK_PAGE);
    let _irq = crate::live::tests::listener_spy();
    // Lose the link immediately after the kick, before opening the DDR header.
    let page = fw.link.clone();
    fake_doorbell::hook(move || page.write(status::EPOCH, u32::MAX));
    let result = fake_doorbell::with_page(bank.clone(), || {
        profile().ready(&fw, Instant::now() + Duration::from_millis(50))
    });
    fake_doorbell::clear_hook();
    assert!(matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))));
    assert_eq!(bank.read(0x2108), 1 << 26);
    assert_eq!(bank.read(0x2114), 0);
}
