use super::*;
use crate::tests::anon;
use rp1_proto::{
    status,
    wake::owner::{CLEAN, DIRTY, offset},
};
const STARTUP_WORD: usize = offset(owner::STARTUP);
const LISTENER_WORD: usize = offset(owner::LISTENER);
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
    let page = crate::tests::anon_with_file(crate::LINK_PAGE, tempfile::tempfile().unwrap());
    page.write(status::ABI, status::ABI_VALUE);
    page.write(status::EPOCH, 2);
    page.write(status::PLAT_PCIE, status::PLAT_PCIE_UP);
    page.write(mailbox::BOOT_EPOCH, 2);
    page.write(mailbox::OFFERED_CAPS, wake::IRQ_STARTUP_CAPS);
    page
}

fn ready(page: &Mapping) {
    page.write(mailbox::ACCEPTED_CAPS, wake::IRQ_STARTUP_CAPS);
    page.write(link::SHM_GENERATION, 2);
    page.write(link::SHM_STATUS, link::SHM_READY);
}

fn startup(profile: &Profile, page: &Mapping, listener: &Listener) -> Result<(wake::Session, u32)> {
    let epoch = profile.startup_epoch(page)?;
    profile.epoch.set(Some(epoch));
    profile.check_offer(page, epoch)?;
    profile.startup(
        page,
        epoch,
        Some(listener),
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
            page.write(link::SHM_REQUEST, wake::REQUEST_TAG | 7);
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
            assert_eq!(
                at_force.read(link::SHM_REQUEST),
                wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS
            );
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
    assert_eq!(
        page.read(link::SHM_REQUEST),
        wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS
    );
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
    let run = |profile: Profile, status, accepted| {
        let page = page();
        let (listener, _peer) = listener();
        ready(&page);
        page.write(link::SHM_STATUS, status);
        page.write(mailbox::ACCEPTED_CAPS, accepted);
        startup(&profile, &page, &listener)
    };
    for caps in [REQUIRED, wake::IRQ_STARTUP_CAPS] {
        assert_eq!(run(profile(), link::SHM_READY, caps).unwrap().1, caps);
    }
    for status in [0x11, 0x13, 0x77] {
        assert!(
            matches!(run(profile(), status, 0), Err(Error::Protocol(Protocol::Status { status: found })) if found == status)
        );
    }
    assert!(matches!(run(profile(), 0x14, 0), Err(Error::Timeout)));
    assert!(matches!(
        run(profile(), 0x15, 0),
        Err(Error::Startup(StartupError::Initialization))
    ));
    assert!(matches!(run(profile(), 1, 1), Err(Error::Unsupported)));
    assert!(matches!(
        run(profile(), 1, 7),
        Err(Error::Protocol(Protocol::InvalidAcceptance {
            accepted: 7,
            offered: 11
        }))
    ));
    let mut greedy = profile();
    greedy.config.required_caps |= wake::CREDIT_WAKE;
    assert!(matches!(run(greedy, 1, 11), Err(Error::Unsupported)));
}

/// Even a single unreadable reply word invalidates the ticket before ACK or cancel.
#[test]
fn a_link_lost_during_startup_leaves_the_mailbox_ticket_alone() {
    use crate::tests::trace::{self, Op};

    for (offset, terminal) in [
        (status::BLOCKS[0] + status::STATE, false),
        (link::SHM_STATUS, false),
        (mailbox::ACCEPTED_CAPS, false),
        (link::SHM_GENERATION, false),
        (link::SHM_STATUS, true),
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

#[test]
fn lost_offered_caps() {
    let page = page();
    page.write(mailbox::OFFERED_CAPS, u32::MAX);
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
            Some(&listener),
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
            Some(Rc::new(listener)),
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
    let bytes = crate::tests::note([None; 2], &[]);
    let index = crate::NoteIndex::from_parsed(&bytes, proto::note::Note::parse(&bytes).unwrap());
    let index = index.unwrap();
    lost_without_stores(|| {
        Session::open(
            &[],
            &index,
            &area,
            &page,
            scope,
            REQUIRED,
            Some(Rc::new(listener)),
        )
    });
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
        profile().ready(&fw, Instant::now() + Duration::from_millis(50), Wait::Irq)
    });
    fake_doorbell::clear_hook();
    assert!(matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))));
    assert_eq!(bank.read(0x2108), 1 << 26);
    assert_eq!(bank.read(0x2114), 0);
}

#[test]
fn pinless_note_is_valid_but_cannot_start() {
    let mut config = profile().config;
    config.startup_doorbell = None;
    config.required_caps = wake::LATCHED_WAKE;
    config.offered_caps = wake::IRQ_RPC_CAPS;
    let bytes = config.encode();
    assert_eq!(bytes[7], 0xff);
    let irq = crate::live::tests::listener_spy();
    crate::tests::trace::start(None);
    proto::shm::take_store_count();
    assert!(matches!(
        Profile::open(LinkWake::parse(&bytes).unwrap()),
        Err(Error::Unsupported)
    ));
    crate::live::tests::no_effects(&irq);
}

fn startup_firmware() -> Firmware {
    use crate::tests::{firmware, note};
    let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
    fw.link = page();
    fw.profile = Some(profile());
    let map = anon(2 * proto::shm::HEADER_REGION_SIZE);
    use sha2::{Digest, Sha256};
    let init =
        unsafe { proto::shm::HeaderInit::begin(map.ptr(), BootEpoch::new(2).unwrap()) }.unwrap();
    let region = fw.region::<u32>("down").unwrap();
    unsafe {
        init.publish(
            fw.link.ptr(),
            &[region],
            &Sha256::digest(&fw.note).into(),
            0,
            wake::IRQ_STARTUP_CAPS,
            || Ok(()),
        )
    }
    .unwrap();
    crate::TEST_HEADER.replace(Some(map));
    crate::TEST_SHM.replace(Some(anon(0x1_0000)));
    fw
}

#[test]
fn a_poll_join_needs_no_owner() {
    use crate::tests::trace;
    let fw = startup_firmware();
    let irq = crate::live::tests::listener_spy();
    ready(&fw.link);
    fw.link.write(STARTUP_WORD, DIRTY);
    fw.link.write(LISTENER_WORD, DIRTY);
    let end = Instant::now() + Duration::from_secs(1);
    trace::start(None);
    proto::shm::take_store_count();
    let session = profile().ready(&fw, end, Wait::Poll).unwrap();
    assert!(session.wake.listener.is_none());
    let log = crate::live::tests::no_effects(&irq);
    assert!(log.iter().all(|&(_, _, at)| !matches!(
        at,
        mailbox::WAIT | mailbox::ACK | STARTUP_WORD | LISTENER_WORD
    )));
}

/// While the starter lives, its lock keeps every other client from posting or ringing.
#[test]
fn a_held_startup_can_finish_while_another_client_waits() {
    use crate::tests::trace::{self, Op};
    for posted in [false, true] {
        let fw = startup_firmware();
        let owner = Owner::acquire(&fw.link, owner::STARTUP, BootEpoch::new(2).unwrap()).unwrap();
        if posted {
            fw.link
                .write(link::SHM_REQUEST, wake::REQUEST_TAG | REQUIRED);
        }
        let end = Instant::now() + Duration::from_millis(10);
        trace::start(None);
        assert!(matches!(
            fw.wait_ready_until_with(end, Wait::Poll),
            Err(Error::Timeout)
        ));
        assert!(Instant::now() >= end);
        assert!(trace::stop().iter().all(|(_, op, _)| *op == Op::Read));
        let peer = fw.link.clone();
        let mut scans = 0;
        trace::start(Some(Box::new(move |(_, op, at)| {
            // Offer check, initial result scan, then a scan after the lock attempt.
            if op == Op::Read && at == status::BLOCKS[1] + status::STATE {
                scans += 1;
                if scans == 3 {
                    ready(&peer);
                }
            }
        })));
        let result = fw.wait_ready_until_with(Instant::now() + Duration::from_secs(1), Wait::Poll);
        let log = trace::stop();
        assert_eq!(result.unwrap(), 2);
        assert!(log.iter().all(|(_, op, _)| *op == Op::Read));
        assert_eq!(fw.link.read(STARTUP_WORD), DIRTY);
        drop(owner);
    }
}

/// A starter killed after its owner word, before or after its request, leaves the start to the
/// next client: it posts and rings once. An answer makes that first attempt Ready; without one it
/// times out and can try again.
#[test]
fn the_next_client_takes_over_from_a_dead_starter() {
    use crate::notify::fake_doorbell;
    use crate::tests::trace::{self, Op};
    let request = wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS;
    for wait in [Wait::Irq, Wait::Poll] {
        for (posted, attempts) in [
            (false, &[false, true][..]),
            (true, &[false, true]),
            (false, &[true]),
            (true, &[true]),
        ] {
            let fw = startup_firmware();
            fw.link.write(STARTUP_WORD, DIRTY);
            if posted {
                fw.link.write(link::SHM_REQUEST, request);
            }
            for &answers in attempts {
                let (socket, _peer) = UnixStream::pair().unwrap();
                socket.set_nonblocking(true).unwrap();
                crate::notify::listener::TEST_IRQ.replace(Some(File::from(OwnedFd::from(socket))));
                let rings = Rc::new(Cell::new(0));
                let (peer, count) = (fw.link.clone(), rings.clone());
                fake_doorbell::hook(move || {
                    count.set(count.get() + 1);
                    assert_eq!(peer.read(STARTUP_WORD), DIRTY);
                    assert_eq!(peer.read(link::SHM_REQUEST), request);
                    if answers {
                        ready(&peer);
                    }
                });
                let budget = Duration::from_millis(if answers { 1000 } else { 20 });
                trace::start(None);
                let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
                    fw.wait_ready_until_with(Instant::now() + budget, wait)
                });
                let log = trace::stop();
                fake_doorbell::clear_hook();
                match result {
                    Ok(generation) => assert!(answers && generation == 2),
                    Err(error) => assert!(!answers && matches!(error, Error::Timeout)),
                }
                assert_eq!(rings.get(), 1, "{wait:?} {posted} {answers}");
                let posts = log
                    .iter()
                    .filter(|&&(_, op, at)| op == Op::Write && at == link::SHM_REQUEST);
                assert_eq!(posts.count(), 1);
                assert_eq!(fw.link.read(STARTUP_WORD), CLEAN);
            }
        }
    }
}

/// RP1 can finish a dead starter's request while the next client takes the lock. The status is
/// read again under the lock, so the request stays as RP1 consumed it.
#[test]
fn a_takeover_leaves_a_consumed_request_alone() {
    use crate::notify::fake_doorbell;
    use crate::tests::trace::{self, Op};
    let request = wake::REQUEST_TAG | REQUIRED;
    for epoch in [2, 4] {
        let fw = startup_firmware();
        fw.link.write(STARTUP_WORD, DIRTY);
        fw.link.write(link::SHM_REQUEST, request);
        fake_doorbell::hook(|| panic!("rang for a consumed request"));
        let peer = fw.link.clone();
        trace::start(Some(Box::new(move |(_, op, at)| {
            if op == Op::Write && at == STARTUP_WORD && peer.read(STARTUP_WORD) == DIRTY {
                if epoch == 2 {
                    ready(&peer);
                } else {
                    peer.write(status::EPOCH, epoch);
                }
            }
        })));
        let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
            fw.wait_ready_until_with(Instant::now() + Duration::from_secs(1), Wait::Poll)
        });
        let log = trace::stop();
        fake_doorbell::clear_hook();
        if epoch == 2 {
            assert_eq!(result.unwrap(), 2);
        } else {
            assert!(matches!(result, Err(Error::PeerDown(PeerDown::Restarted))));
        }
        assert!(
            !log.iter()
                .any(|&(_, op, at)| op == Op::Write && at == link::SHM_REQUEST)
        );
        assert_eq!(fw.link.read(link::SHM_REQUEST), request);
    }
}

#[test]
fn dirty_listener_allows_irq_start_and_ready_join() {
    use crate::notify::fake_doorbell;
    for join in [false, true] {
        let fw = startup_firmware();
        fw.link.write(LISTENER_WORD, DIRTY);
        fw.link.write(mailbox::WAIT, 1);
        let irq = crate::live::tests::listener_spy();
        if join {
            ready(&fw.link);
        }
        let peer = fw.link.clone();
        fake_doorbell::hook(move || {
            assert!(!join);
            assert_eq!(peer.read(mailbox::WAIT), 3);
            ready(&peer);
        });
        let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
            fw.wait_ready(Duration::from_secs(1))
        });
        fake_doorbell::clear_hook();
        assert_eq!(result.unwrap(), 2);
        assert_eq!(irq.metadata().unwrap().len(), 4);
        assert_eq!(fw.link.read(LISTENER_WORD), DIRTY);
        assert!(matches!(
            fw.wait_ready_until_with(Instant::now(), Wait::Poll),
            Err(Error::Unsupported)
        ));
        assert_eq!(fw.wait_ready(Duration::ZERO).unwrap(), 2);
        let page = fw.link.clone();
        drop(fw);
        assert_eq!(page.read(LISTENER_WORD), CLEAN);
    }
}

#[test]
fn poll_start_reaches_ready_or_retries_after_timeout_on_the_same_handle() {
    use crate::notify::fake_doorbell;
    for delayed in [false, true] {
        let fw = startup_firmware();
        let peer = fw.link.clone();
        fake_doorbell::hook(move || {
            assert_eq!(
                peer.read(link::SHM_REQUEST),
                wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS
            );
            if !delayed {
                ready(&peer);
            }
        });
        let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
            fw.wait_ready_until_with(Instant::now() + Duration::from_millis(50), Wait::Poll)
        });
        fake_doorbell::clear_hook();
        if delayed {
            assert!(matches!(result, Err(Error::Timeout)));
            assert_eq!(
                fw.link.read(link::SHM_REQUEST),
                wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS
            );
            ready(&fw.link);
        } else {
            assert_eq!(result.unwrap(), 2);
        }
        assert_eq!(fw.link.read(STARTUP_WORD), CLEAN);
        assert_eq!(fw.link.read(LISTENER_WORD), 0);
        assert_eq!(
            fw.wait_ready_until_with(Instant::now(), Wait::Poll)
                .unwrap(),
            2
        );
        assert!(matches!(
            fw.wait_ready(Duration::ZERO),
            Err(Error::Unsupported)
        ));
    }
}

#[test]
fn irq_timeout_releases_both_owners_for_retry() {
    use crate::notify::fake_doorbell;
    let fw = startup_firmware();
    let (socket, _peer) = UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    crate::notify::listener::TEST_IRQ.replace(Some(File::from(OwnedFd::from(socket))));
    let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
        fw.wait_ready(Duration::from_millis(50))
    });
    assert!(matches!(result, Err(Error::Timeout)));
    assert_eq!(
        fw.link.read(link::SHM_REQUEST),
        wake::REQUEST_TAG | wake::IRQ_STARTUP_CAPS
    );
    assert_eq!(
        (fw.link.read(STARTUP_WORD), fw.link.read(LISTENER_WORD)),
        (CLEAN, CLEAN)
    );
    ready(&fw.link);
    let _irq = crate::live::tests::listener_spy();
    assert_eq!(fw.wait_ready(Duration::from_secs(1)).unwrap(), 2);
}

#[test]
fn byte_zero_is_shared_and_excludes_reinitialization() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let a = File::open(file.path()).unwrap();
    let b = file.reopen().unwrap();
    owner::lock(&a, 0).unwrap();
    owner::lock(&b, 0).unwrap();
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = libc::F_WRLCK as _;
    range.l_len = 1;
    let exclusive = || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &range) };
    assert_eq!(exclusive(), -1);
    drop((a, b));
    assert_eq!(exclusive(), 0);
    assert!(matches!(
        owner::lock(&file.reopen().unwrap(), 0),
        Err(Error::Busy)
    ));
}

#[test]
fn corrupt_owner_is_preserved_and_epoch_change_withholds_clean() {
    let page = page();
    for byte in [owner::STARTUP, owner::LISTENER] {
        page.write(offset(byte), 3);
        let take = || Owner::acquire(&page, byte, BootEpoch::new(2).unwrap());
        assert!(matches!(take(), Err(Error::Io(_))));
        assert_eq!(page.read(offset(byte)), 3);
        page.write(offset(byte), CLEAN);
        let held = take().unwrap();
        page.write(status::EPOCH, 3);
        drop(held);
        assert_eq!(page.read(offset(byte)), DIRTY);
        page.write(status::EPOCH, 2);
    }
}

#[test]
fn startup_and_listener_are_independent_ofd_locks_and_cleanly_handed_off() {
    let page = page();
    let epoch = BootEpoch::new(2).unwrap();
    let take = |byte| Owner::acquire(&page, byte, epoch);
    let startup = take(owner::STARTUP).unwrap();
    assert!(matches!(take(owner::STARTUP), Err(Error::Busy)));
    let irq = take(owner::LISTENER).unwrap();
    assert_eq!((page.read(STARTUP_WORD), page.read(LISTENER_WORD)), (1, 1));
    drop(startup);
    assert_eq!((page.read(STARTUP_WORD), page.read(LISTENER_WORD)), (2, 1));
    drop(take(owner::STARTUP).unwrap());
    assert!(matches!(take(owner::LISTENER), Err(Error::Busy)));
    drop(irq);
    assert_eq!(page.read(LISTENER_WORD), 2);
}

#[test]
fn poll_posts_and_kicks_without_the_listener_or_its_tickets() {
    use crate::notify::fake_doorbell;
    use crate::tests::{firmware, note, trace};
    let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
    fw.link = page();
    fw.link.write(LISTENER_WORD, 1);
    let irq = crate::live::tests::listener_spy();
    let peer = fw.link.clone();
    fake_doorbell::hook(move || {
        assert_eq!(peer.read(STARTUP_WORD), 1);
        assert_eq!(peer.read(link::SHM_REQUEST), 0x5251_000b);
        peer.write(link::SHM_STATUS, 0x15);
    });
    trace::start(None);
    proto::shm::take_store_count();
    let result = fake_doorbell::with_page(anon(crate::LINK_PAGE), || {
        profile().ready(&fw, Instant::now() + Duration::from_secs(1), Wait::Poll)
    });
    let log = trace::stop();
    fake_doorbell::clear_hook();
    assert!(matches!(
        result,
        Err(Error::Startup(StartupError::Initialization))
    ));
    assert_eq!(proto::shm::take_store_count(), 0);
    assert_eq!(irq.metadata().unwrap().len(), 0);
    assert!(
        log.iter()
            .all(|&(_, _, at)| !matches!(at, mailbox::WAIT | mailbox::ACK | LISTENER_WORD))
    );
    assert_eq!(fw.link.read(STARTUP_WORD), 2);
}

// Only the sampled word and the inherited arm survive earlier starters.
#[test]
fn last_starter_handles_inherited_samples_and_ticket_histories() {
    let tag = wake::REQUEST_TAG;
    for poll in [false, true] {
        for fail in [false, true] {
            last_starter(0, 0, poll, fail);
            for sample in [tag | 7, tag | 3, tag | 11] {
                for arm in 1..=4 {
                    last_starter(sample, arm, poll, fail);
                }
            }
        }
    }
}

fn last_starter(sample: u32, arm: u32, poll: bool, fail: bool) {
    let tag = wake::REQUEST_TAG;
    let page = page();
    let (listener, _peer) = listener();
    let epoch = BootEpoch::new(2).unwrap();
    page.write(mailbox::WAIT, arm);
    page.write(link::SHM_REQUEST, sample);
    // A valid earlier sample can finish after C has replaced the word.
    let admitted = wake::startup_caps(page.read(link::SHM_REQUEST), 11, 3);
    let expected = if sample == tag | 3 { 3 } else { 11 };
    let peer = page.clone();
    crate::notify::fake_doorbell::hook(move || {
        assert_eq!(peer.read(link::SHM_REQUEST), tag | 11);
        let caps = admitted
            .or_else(|| wake::startup_caps(peer.read(link::SHM_REQUEST), 11, 3))
            .unwrap();
        assert_eq!(caps, expected);
        if fail {
            peer.write(link::SHM_STATUS, 0x15);
        } else {
            peer.write(mailbox::ACCEPTED_CAPS, caps);
            peer.write(link::SHM_GENERATION, 6);
            peer.write(link::SHM_STATUS, link::SHM_READY);
        }
        if !poll {
            let mut relay =
                unsafe { Words::link(peer.ptr()).publisher(epoch, || Ok(epoch)) }.unwrap();
            assert!(
                relay
                    .publish(|| {
                        assert_ne!(peer.read(link::SHM_STATUS), 0);
                    })
                    .unwrap()
            );
        }
    });
    let result = profile().startup(
        &page,
        epoch,
        (!poll).then_some(&listener),
        Instant::now() + Duration::from_secs(1),
        |pin| Ok(Doorbell::new(anon(crate::LINK_PAGE), 0, pin)),
    );
    crate::notify::fake_doorbell::clear_hook();
    if fail {
        assert!(matches!(
            result,
            Err(Error::Startup(StartupError::Initialization))
        ));
    } else {
        assert_eq!(
            result.unwrap(),
            (wake::Session::new(2, 6).unwrap(), expected)
        );
    }
    if poll {
        assert_eq!(
            (page.read(mailbox::WAIT), page.read(mailbox::ACK)),
            (arm, 0)
        );
    } else {
        assert!(page.read(mailbox::SEQ) > arm);
        assert_eq!(page.read(mailbox::ACK), page.read(mailbox::SEQ));
    }
}

#[test]
fn failed_force_readback_leaves_both_owners_dirty() {
    use crate::{
        notify::fake_doorbell,
        tests::{firmware, note},
    };
    let mut fw = firmware(note([None; 2], &[("down", 1, false)]), None);
    fw.link = page();
    let _irq = crate::live::tests::listener_spy();
    let bank = anon(crate::LINK_PAGE);
    bank.write(0x108, u32::MAX);
    let result = fake_doorbell::with_page(bank, || {
        profile().ready(&fw, Instant::now() + Duration::from_secs(1), Wait::Irq)
    });
    assert!(matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))));
    assert_eq!(
        (fw.link.read(STARTUP_WORD), fw.link.read(LISTENER_WORD)),
        (1, 1)
    );
    assert_eq!(
        (fw.link.read(mailbox::WAIT), fw.link.read(mailbox::ACK)),
        (1, 0)
    );
}

#[test]
fn delayed_relay_wakes_the_armed_starter_after_the_last_scan() {
    use crate::tests::trace::{self, Op};
    let page = page();
    let (listener, mut vector) = listener();
    let kicked = Rc::new(Cell::new(false));
    let flag = kicked.clone();
    crate::notify::fake_doorbell::hook(move || flag.set(true));
    let peer = page.clone();
    let mut previous = None;
    trace::start(Some(Box::new(move |(_, op, at)| {
        // Publish just after the status load that will return zero to wait_startup.
        if kicked.get()
            && op == Op::Read
            && at == link::SHM_STATUS
            && previous == Some(status::BLOCKS[1] + status::STATE)
        {
            kicked.set(false);
            ready(&peer);
            let epoch = BootEpoch::new(2).unwrap();
            let mut relay =
                unsafe { Words::link(peer.ptr()).publisher(epoch, || Ok(epoch)) }.unwrap();
            assert!(
                relay
                    .publish(|| {
                        assert_eq!(peer.read(link::SHM_STATUS), 1);
                    })
                    .unwrap()
            );
            vector.write_all(&1u32.to_ne_bytes()).unwrap();
        }
        previous = Some(at);
    })));
    let result = startup(&profile(), &page, &listener);
    trace::stop();
    crate::notify::fake_doorbell::clear_hook();
    assert_eq!(result.unwrap().1, 11);
    assert_eq!((page.read(mailbox::SEQ), page.read(mailbox::ACK)), (1, 1));
}
