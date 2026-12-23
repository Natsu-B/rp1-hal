use super::*;
use crate::{
    CoreState, LINK_PAGE,
    link_wake::WakeSession,
    notify, open_exclusive, shm,
    tests::{
        anon, anon_with_file, firmware, named_note, new_session, rung, session_with_caps, trace,
    },
};
use rp1_proto::link;
use std::fs;

const RINGS: &[(&str, u8, bool)] = &[("ping-dn", 2, false), ("ping-up", 2, false)];

#[test]
fn pair_names_and_kinds_are_checked_before_uio() {
    let bytes = named_note([None; 2], RINGS, &["ping"], 1);
    let note = Note::parse(&bytes).unwrap();
    assert!(pair::<u32, u32>(note, "ping", true).is_ok());
    for (name, rpc) in [
        ("ping", false),
        ("ping-dn", true),
        ("other", true),
        ("other", false),
    ] {
        assert!(matches!(
            pair::<u32, u32>(note, name, rpc),
            Err(Error::NoSuchEndpoint)
        ));
    }
    assert!(matches!(
        pair::<u32, u64>(note, "ping", true),
        Err(Error::WrongEndpoint)
    ));
}

#[test]
fn channel_owns_both_maps_and_releases_the_first_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for name in ["ping-up", "ping-dn"] {
        fs::write(dir.join(name), []).unwrap();
    }
    let fw = firmware(named_note([None; 2], RINGS, &[], 1), Some(new_session()));
    let mut opened = Vec::new();
    let mut map = |_: &Session, r: &ShmRegion<'_>| {
        opened.push(r.name.to_owned());
        Ok(anon_with_file(
            r.ddr_len as usize,
            open_exclusive(&dir.join(r.name))?,
        ))
    };
    let held = open_exclusive(&dir.join("ping-dn")).unwrap();
    assert!(matches!(
        fw.open_pair::<u32, u32>("ping", false, &mut map),
        Err(Error::Busy)
    ));
    drop(open_exclusive(&dir.join("ping-up")).unwrap());
    drop(held);
    let (channel, _, _) = fw.open_pair::<u32, u32>("ping", false, &mut map).unwrap();
    assert!(matches!(
        fw.open_pair::<u32, u32>("ping", false, &mut map),
        Err(Error::Busy)
    ));
    assert_eq!(
        opened,
        ["ping-up", "ping-dn", "ping-up", "ping-dn", "ping-up"]
    );
    drop(fw);
    let (mut tx, mut rx) = channel.split();
    tx.send(&1).unwrap();
    assert_eq!(rx.try_recv().unwrap(), None);
    drop((tx, rx));
    drop(open_exclusive(&dir.join("ping-up")).unwrap());
    drop(open_exclusive(&dir.join("ping-dn")).unwrap());
}

/// A former client that ended between a seq commit and its doorbell, seen through the open of
/// the whole channel, on a session with and without a listener.
#[test]
fn a_new_channel_rings_for_a_spent_ticket_of_either_ring() {
    use proto::shm::wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT, RX_ACK, RX_SEQ, RX_WAIT};
    const DEPTH: u32 = 4;
    let caps = proto::wake::LATCHED_WAKE | proto::wake::CREDIT_WAKE;
    let rings = &[("x-dn", 2, true), ("x-up", 2, true)];
    for irq in [true, false] {
        for spent in ["neither", "x-dn", "x-up"] {
            let (mut session, _peer) = session_with_caps(caps);
            if !irq {
                let session = Rc::get_mut(&mut session).unwrap();
                let scope = session.header.session().unwrap();
                session.wake = WakeSession::new(None, &session.link, scope, caps).unwrap();
            }
            let link = session.link.clone();
            let fw = firmware(
                named_note([None, Some(27)], rings, &[], DEPTH),
                Some(session),
            );
            let (down, up) = (anon(65536), anon(65536));
            let sram = |name| fw.region::<u32>(name).unwrap().sram_offset as usize;
            // The Linux -> RP1 ring is empty and the RP1 -> Linux ring full.
            up.write(shm::HEAD, DEPTH);
            let (ddr, wait, ack, seq) = match spent {
                "x-up" => (&up, CREDIT_WAIT, CREDIT_ACK, sram("x-up") + CREDIT_SEQ),
                _ => (&down, RX_WAIT, RX_ACK, sram("x-dn") + RX_SEQ),
            };
            ddr.write(wait, 5);
            ddr.write(ack, if spent == "neither" { 5 } else { 3 });
            link.write(seq, 5);

            let page = anon(LINK_PAGE);
            let (channel, _, _) = notify::fake_doorbell::with_page(page.clone(), || {
                fw.open_pair::<u32, u32>("x", false, |_, r| {
                    Ok(if r.name == "x-up" { &up } else { &down }.clone())
                })
            })
            .unwrap();
            assert_eq!(rung(&page), spent != "neither", "irq={irq} {spent}");
            assert_eq!(link.read(seq), 5);
            assert_eq!(channel.rx.ticket.is_some(), irq);
        }
    }
}

struct Rig {
    fw: Firmware,
    down: Rc<Mapping>,
    up: Rc<Mapping>,
}

impl Rig {
    fn new(depth: u32, index: u32) -> Self {
        let fw = firmware(
            named_note([None; 2], RINGS, &["ping"], depth),
            Some(new_session()),
        );
        let down = anon(65536);
        let up = anon(65536);
        fw.session().unwrap().link.write(0x200 + shm::HEAD, index);
        fw.session().unwrap().link.write(0x300 + shm::TAIL, index);
        down.write(shm::TAIL, index);
        up.write(shm::HEAD, index);
        Self { fw, down, up }
    }

    fn client(&self) -> Client<u32, u32> {
        let (Channel { tx, rx }, depth, request_wake) = self
            .fw
            .open_pair("ping", true, |_, r| {
                Ok(if r.kind == ShmKind::RingToLinux {
                    self.up.clone()
                } else {
                    self.down.clone()
                })
            })
            .unwrap();
        Client::new(tx, rx, depth, request_wake).unwrap()
    }

    fn server(&self) -> (shm::RingRx<u32>, shm::RingTx<u32>) {
        let (down, up) =
            pair::<u32, u32>(Note::parse(&self.fw.note).unwrap(), "ping", true).unwrap();
        let link = &self.fw.session().unwrap().link;
        let ov = shm::Overflow::Reject;
        let rx = unsafe {
            shm::RingRx::attach(
                link.ptr().add(down.sram_offset as usize),
                down.sram_len as usize,
                self.down.ptr(),
                self.down.len,
                down.depth,
                ov,
            )
        }
        .unwrap();
        let tx = unsafe {
            shm::RingTx::attach(
                self.up.ptr(),
                self.up.len,
                link.ptr().add(up.sram_offset as usize),
                up.sram_len as usize,
                up.depth,
                ov,
            )
        }
        .unwrap();
        (rx, tx)
    }
}

#[test]
fn rpc_discards_late_replies_after_reopen_and_index_wrap() {
    let rig = Rig::new(2, u32::MAX);
    let (mut requests, mut replies) = rig.server();
    let mut old = rig.client();
    old.post(&1).unwrap();
    drop(old);
    let mut client = rig.client();
    // RP1 serves both requests at the read that completes the second request's head (the
    // poll writer's BAR2 generation read), in the caller's thread: the late reply to the old
    // client's request lands before the new one.
    let generation = rig.fw.session().unwrap().link.ptr() as usize;
    let mut served = false;
    let serve = Box::new(move |(base, op, offset): trace::Access| {
        if served || (base, op, offset) != (generation, trace::Op::Read, link::SHM_GENERATION) {
            return;
        }
        served = true;
        assert_eq!(requests.pop().unwrap(), Some(1));
        let second = requests.pop().unwrap().unwrap();
        replies.push(&1).unwrap();
        replies.push(&second).unwrap();
    });
    trace::start(Some(serve));
    let result = client.call(&2, Duration::from_secs(1));
    trace::stop();
    assert_eq!(result.unwrap(), 2);
    assert_eq!(client.rx.tail(), 1);
}

#[test]
fn rpc_reports_capacity_timeout_and_peer_down() {
    let rig = Rig::new(1, 0);
    let (mut requests, mut replies) = rig.server();
    let mut client = rig.client();
    // A call whose deadline has passed publishes nothing.
    assert!(matches!(
        client.call(&6, Duration::ZERO),
        Err(Error::Timeout)
    ));
    client.post(&7).unwrap();
    assert!(matches!(client.post(&8), Err(Error::Busy)));
    assert_eq!(requests.pop().unwrap(), Some(7));
    replies.push(&7).unwrap();
    assert!(matches!(
        client.call(&8, Duration::from_millis(1)),
        Err(Error::Timeout)
    ));
    assert_eq!(requests.pop().unwrap(), Some(8));
    let link = rig.fw.session().unwrap().link.clone();
    assert_eq!(link.len, LINK_PAGE);
    link.write(
        proto::status::BLOCKS[1] + proto::status::STATE,
        CoreState::Panicked.word(),
    );
    assert!(matches!(
        client.post(&9),
        Err(Error::PeerDown(crate::PeerDown::Terminal {
            core: 1,
            state: CoreState::Panicked,
            ..
        }))
    ));
}

#[test]
fn rpc_takes_the_reply_available_at_the_deadline() {
    let rig = Rig::new(2, 0);
    let (mut requests, mut replies) = rig.server();
    let mut client = rig.client();
    for value in [7, 8] {
        client.post(&value).unwrap();
        assert_eq!(requests.pop().unwrap(), Some(value));
    }
    for value in [7, 8] {
        replies.push(&value).unwrap();
    }
    assert_eq!(client.wait_reply(1, Instant::now()).unwrap(), 8);
}

mod direct {
    use super::*;
    use crate::{PeerDown, WaitState, Waitable, notify::fake_doorbell, tests::session_with_caps};
    use rp1_proto::{
        link,
        shm::wake::{RPC_WAIT_HEAD, RX_SEQ, RX_WAIT},
        status,
        wake::IRQ_RPC_CAPS,
    };
    use std::{
        cell::RefCell,
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    const DOWN: usize = 0x200;
    const UP: usize = 0x300;
    const DOORBELL: usize = 0x2114;
    const BUDGET: Duration = Duration::from_millis(30);

    struct Vector {
        peer: UnixStream,
        deliveries: u32,
        enabled: bool,
        pending: bool,
    }

    impl Vector {
        fn sync_enable(&mut self) {
            let mut word = [0; 4];
            loop {
                match self.peer.read(&mut word) {
                    Ok(4) => assert_eq!(u32::from_ne_bytes(word), 1),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                    result => panic!("bad UIO enable {result:?}"),
                }
                self.enabled = true;
                if std::mem::take(&mut self.pending) {
                    self.pulse();
                }
            }
        }

        fn pulse(&mut self) {
            if std::mem::take(&mut self.enabled) {
                self.deliveries += 1;
                self.peer.write_all(&self.deliveries.to_ne_bytes()).unwrap();
            } else {
                self.pending = true;
            }
        }
    }

    struct Direct {
        rig: Rig,
        page: Rc<Mapping>,
        vector: Rc<RefCell<Vector>>,
    }

    impl Direct {
        fn new() -> Self {
            Self::with_caps(IRQ_RPC_CAPS)
        }

        fn with_caps(caps: u32) -> Self {
            let (session, peer) = session_with_caps(caps);
            let rings = [("ping-dn", 2, true), ("ping-up", 2, true)];
            let fw = firmware(
                named_note([None, Some(27)], &rings, &["ping"], 4),
                Some(session),
            );
            let mut vector = Vector {
                peer,
                deliveries: 0,
                enabled: false,
                pending: false,
            };
            vector.sync_enable();
            assert!(vector.enabled);
            Self {
                rig: Rig {
                    fw,
                    down: anon(65536),
                    up: anon(65536),
                },
                page: anon(0x4000),
                vector: Rc::new(RefCell::new(vector)),
            }
        }

        fn link(&self) -> Rc<Mapping> {
            self.rig.fw.session().unwrap().link.clone()
        }

        fn open(&self) -> Result<Client<u32, u32>> {
            let (client, direct) = self.open_any()?;
            assert!(direct);
            Ok(client)
        }

        /// The client, and whether it is direct (`RPC_REPLY_WAKE` negotiated).
        fn open_any(&self) -> Result<(Client<u32, u32>, bool)> {
            let (Channel { tx, rx }, depth, direct) =
                fake_doorbell::with_page(self.page.clone(), || {
                    self.rig.fw.open_pair("ping", true, |_, region| {
                        Ok(if region.kind == ShmKind::RingToLinux {
                            self.rig.up.clone()
                        } else {
                            self.rig.down.clone()
                        })
                    })
                })?;
            Ok((Client::new(tx, rx, depth, direct)?, direct))
        }

        fn hook(
            &self,
            mut step: impl FnMut(
                &Mapping,
                &Mapping,
                &mut Vector,
                &mut shm::RingRx<u32>,
                &mut shm::RingTx<u32>,
            ) + 'static,
        ) {
            let (mut requests, mut replies) = self.rig.server();
            let (link, up, vector) = (self.link(), self.rig.up.clone(), self.vector.clone());
            fake_doorbell::hook(move || {
                let mut vector = vector.borrow_mut();
                vector.sync_enable();
                step(&link, &up, &mut vector, &mut requests, &mut replies);
            });
        }
    }

    fn poll_session() -> Direct {
        let caps = IRQ_RPC_CAPS | proto::wake::CREDIT_WAKE;
        let mut direct = Direct::with_caps(caps);
        let session = Rc::get_mut(direct.rig.fw.session.get_mut().as_mut().unwrap()).unwrap();
        session.wake =
            WakeSession::new(None, &session.link, session.header.session().unwrap(), caps).unwrap();
        direct
    }

    #[test]
    fn poll_rpc_forces_request_without_requesting_a_reply_interrupt() {
        let direct = poll_session();
        direct.link().write(UP + RX_WAIT, 7);
        let mut client = direct.open().unwrap();
        let (mut requests, mut replies) = direct.rig.server();
        fake_doorbell::hook(move || {
            assert_eq!(requests.pop_request(), Ok(Some((17, false))));
            replies.push(&18).unwrap();
        });
        let result = client.call(&17, BUDGET);
        fake_doorbell::clear_hook();
        assert_eq!(result.unwrap(), 18);
        assert_eq!(direct.link().read(UP + RX_WAIT), 7);
        assert_eq!(direct.page.read(DOORBELL), 1 << 27);
    }

    #[test]
    fn poll_session_checks_irq_rings_for_data_and_space_without_a_wait_set() {
        let direct = poll_session();
        let fw = &direct.rig.fw;
        let session = fw.session().unwrap();
        let (down, up) = pair::<u32, u32>(Note::parse(&fw.note).unwrap(), "ping", true).unwrap();
        let (mut tx, mut rx) = fake_doorbell::with_page(direct.page.clone(), || {
            let tx = fw
                .attach_tx::<u32>(down, direct.rig.down.clone(), session.clone(), false, false)
                .unwrap();
            let rx = fw
                .attach_rx::<u32>(up, direct.rig.up.clone(), session, false)
                .unwrap();
            (tx, rx)
        });
        let (mut requests, mut replies) = direct.rig.server();
        assert!(matches!(
            fw.wait_set(&mut [&mut rx]),
            Err(Error::Unsupported)
        ));
        assert!(matches!(
            fw.wait_set(&mut [&mut tx]),
            Err(Error::Unsupported)
        ));
        assert!(matches!(
            rx.recv(Duration::from_millis(2)),
            Err(Error::Timeout)
        ));
        replies.push(&19).unwrap();
        assert_eq!(rx.recv(BUDGET).unwrap(), 19);
        for i in 0..4 {
            tx.send(&i).unwrap();
        }
        assert!(matches!(
            tx.send_until(&4, Instant::now() + Duration::from_millis(2)),
            Err(Error::Timeout)
        ));
        assert_eq!(requests.pop().unwrap(), Some(0));
        tx.send_until(&4, Instant::now() + BUDGET).unwrap();
        for i in 1..=4 {
            assert_eq!(requests.pop().unwrap(), Some(i));
        }
        assert_eq!(direct.link().read(UP + RX_WAIT), 0);
    }

    #[test]
    fn ready_first_burst_and_masked_replay() {
        for extra_pulse in [false, true] {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            direct.hook(move |link, _, vector, requests, replies| {
                let (value, requested) = requests.pop_request().unwrap().unwrap();
                assert!(requested);
                replies.push(&value).unwrap();
                assert_eq!(link.read(UP + RX_WAIT) & 1, 0);
                if extra_pulse {
                    vector.pulse();
                }
            });
            for value in [19, 23] {
                assert_eq!(client.call(&value, BUDGET).unwrap(), value);
            }
            fake_doorbell::clear_hook();
            assert_eq!(client.wait_stats(), Default::default());
            assert_eq!(direct.vector.borrow().pending, extra_pulse);

            let channel = anon(4096);
            let mut region =
                pair::<u32, u32>(Note::parse(&direct.rig.fw.note).unwrap(), "ping", true)
                    .unwrap()
                    .1;
            region.sram_offset += 0x100;
            let session = direct.rig.fw.session().unwrap();
            let mut rx = direct
                .rig
                .fw
                .attach_rx::<u32>(region, channel, session.clone(), false)
                .unwrap();
            let mut ends: [&mut dyn Waitable; 1] = [&mut rx];
            let mut wait = direct.rig.fw.wait_set(&mut ends).unwrap();
            assert_eq!(
                wait.prepare(Instant::now() + BUDGET).unwrap(),
                WaitState::Armed
            );
            direct.vector.borrow_mut().sync_enable();
            if extra_pulse {
                assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Armed);
            }
            drop(wait);
            assert_eq!(rx.wait_stats().woken, u64::from(extra_pulse));
            assert_eq!(
                direct.vector.borrow().deliveries,
                if extra_pulse { 2 } else { 0 }
            );
            assert_eq!(rx.try_recv().unwrap(), None);
        }
    }

    #[test]
    fn direct_client_ready_first_then_intake_before_asking_for_an_irq() {
        let direct = Direct::new();
        let mut client = direct.open().unwrap();
        direct.vector.borrow_mut().pulse();
        let mut deferred = None;
        direct.hook(move |link, up, irq, requests, replies| {
            let ticket = link.read(UP + RX_WAIT);
            if ticket & 1 != 0 {
                assert!(
                    irq.enabled,
                    "take the old count before asking for a reply IRQ"
                );
                let value = deferred.take().unwrap();
                assert_eq!(
                    requests.pop_request(),
                    Ok(None),
                    "reply force resubmitted the RPC"
                );
                replies.push(&value).unwrap();
                assert_eq!(link.read(UP + RPC_WAIT_HEAD), replies.head());
                up.write(RX_SEQ, ticket);
                irq.pulse();
            } else {
                let (value, requested) = requests.pop_request().unwrap().unwrap();
                assert!(requested);
                assert!(!irq.enabled);
                if value == 7 {
                    replies.push(&value).unwrap();
                } else {
                    deferred = Some(value);
                }
            }
        });
        assert_eq!(client.call(&7, BUDGET).unwrap(), 7);
        assert_eq!(client.wait_stats(), Default::default());
        assert_eq!(client.call(&9, BUDGET).unwrap(), 9);
        fake_doorbell::clear_hook();
        direct.vector.borrow_mut().sync_enable();
        assert_eq!(direct.vector.borrow().deliveries, 2);
        assert_eq!(client.wait_stats().woken, 1);
        assert_eq!(client.wait_stats().deadline_checks, 0);
        assert_eq!(direct.link().read(UP + RX_WAIT) & 1, 0);
    }

    #[test]
    fn an_expired_call_times_out_even_while_the_listener_is_held() {
        let direct = Direct::new();
        let mut client = direct.open().unwrap();
        let session = direct.rig.fw.session().unwrap();
        // An external `WaitSet::prepare` on another endpoint of the session holds it.
        let _held = session.wake.claim_listener().unwrap();
        let head = direct.link().read(DOWN + shm::HEAD);
        assert!(matches!(
            client.call_until(&7, Instant::now()),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            client.call(&7, Duration::ZERO),
            Err(Error::Timeout)
        ));
        assert_eq!(
            direct.link().read(DOWN + shm::HEAD),
            head,
            "published a request"
        );
    }

    /// A live call on either IRQ path, direct or with an RX ticket (`RPC_REPLY_WAKE` not
    /// negotiated), returns `Busy` while another wait holds the listener, and publishes nothing:
    /// a request reported as `Busy` must not reach RP1, or a retry would run it twice.
    #[test]
    fn a_held_listener_makes_a_live_call_busy_before_it_publishes() {
        use rp1_proto::wake::RPC_REPLY_WAKE;
        for caps in [IRQ_RPC_CAPS, IRQ_RPC_CAPS & !RPC_REPLY_WAKE] {
            let direct = Direct::with_caps(caps);
            let (mut client, is_direct) = direct.open_any().unwrap();
            assert_eq!(is_direct, caps & RPC_REPLY_WAKE != 0);
            // RP1 waits for requests (an RX ticket for the request writer to publish) and
            // answers whatever reaches it.
            direct.rig.down.write(RX_WAIT, 1);
            direct.hook(|_, _, _, requests, replies| {
                while let Some((value, _)) = requests.pop_request().unwrap() {
                    replies.push(&value).unwrap();
                }
            });
            let session = direct.rig.fw.session().unwrap();
            let head = direct.link().read(DOWN + shm::HEAD);
            {
                // An external `WaitSet::prepare` on another endpoint of the session holds it.
                let _held = session.wake.claim_listener().unwrap();
                let result = client.call(&7, BUDGET);
                assert!(matches!(result, Err(Error::Busy)), "{caps:#x}: {result:?}");
                assert_eq!(
                    direct.link().read(DOWN + shm::HEAD),
                    head,
                    "{caps:#x}: published a request reported as Busy"
                );
                assert!(matches!(
                    client.call_until(&7, Instant::now()),
                    Err(Error::Timeout)
                ));
                assert_eq!(direct.link().read(DOWN + shm::HEAD), head);
            }
            // Once the listener is free the retry runs the request once.
            assert_eq!(client.call(&8, BUDGET).unwrap(), 8, "{caps:#x}");
            fake_doorbell::clear_hook();
            assert_eq!(client.rx.tail(), head.wrapping_add(1));
        }
    }

    #[test]
    fn late_ready_reply_keeps_the_first_peer_scan_unless_a_count_arrived() {
        for notified in [false, true] {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            let session = client.rx.session.clone();
            let wake = &session.wake;
            client.check_requested_peer(wake).unwrap();
            assert_eq!(client.take_requested_reply(0).unwrap(), None);

            let (_, mut replies) = direct.rig.server();
            replies.push(&7).unwrap();
            let link = direct.link();
            let block = status::BLOCKS[1];
            link.write(block + status::REASON, 5);
            link.write(block + status::STATE, CoreState::Panicked.word());
            if notified {
                direct.vector.borrow_mut().pulse();
            }
            let mut ticket = client.rx.ticket.take().unwrap();
            let end = Instant::now() + BUDGET;
            let result = client.wait_armed_reply(wake, &mut ticket, 0, end);
            if notified {
                assert!(matches!(
                    result,
                    Err(Error::PeerDown(PeerDown::Terminal {
                        core: 1,
                        state: CoreState::Panicked,
                        reason: 5,
                    }))
                ));
                assert_eq!(client.rx.tail(), 0);
            } else {
                assert_eq!(result.unwrap(), 7);
                assert_eq!(client.rx.tail(), 1);
            }
            assert_eq!(direct.link().read(UP + RX_WAIT) & 1, 0);
            assert_eq!(direct.page.read(DOORBELL), 0);
        }
    }

    #[test]
    fn late_ready_reply_still_checks_the_live_boot_epoch() {
        let direct = Direct::new();
        let mut client = direct.open().unwrap();
        let session = client.rx.session.clone();
        let wake = &session.wake;
        client.check_requested_peer(wake).unwrap();
        assert_eq!(client.take_requested_reply(0).unwrap(), None);

        let (_, mut replies) = direct.rig.server();
        replies.push(&7).unwrap();
        let link = direct.link();
        link.write(status::EPOCH, 4);
        let mut ticket = client.rx.ticket.take().unwrap();
        assert!(matches!(
            client.wait_armed_reply(wake, &mut ticket, 0, Instant::now() + BUDGET),
            Err(Error::PeerDown(PeerDown::Restarted))
        ));
        assert_eq!(client.rx.tail(), 0);
        assert_eq!(link.read(UP + RX_WAIT) & 1, 0);
    }

    #[derive(Clone, Copy)]
    enum Deadline {
        Reply,
        Empty,
        Terminal,
        Restarted,
    }

    #[test]
    fn direct_client_checks_data_and_peer_at_deadline_without_an_irq() {
        use Deadline::*;
        for case in [Reply, Empty, Terminal, Restarted] {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            direct.hook(move |link, _, _, requests, replies| {
                if link.read(UP + RX_WAIT) & 1 == 0 {
                    assert_eq!(requests.pop_request(), Ok(Some((7, true))));
                    return;
                }
                if !matches!(case, Empty) {
                    replies.push(&7).unwrap();
                }
                match case {
                    Terminal => {
                        let block = status::BLOCKS[1];
                        link.write(block + status::REASON, 5);
                        link.write(block + status::STATE, CoreState::Panicked.word());
                    }
                    Restarted => link.write(status::EPOCH, 4),
                    _ => {}
                }
            });
            let result = client.call(&7, BUDGET);
            fake_doorbell::clear_hook();
            match case {
                Reply => {
                    assert_eq!(result.unwrap(), 7);
                    assert_eq!(client.wait_stats().late, 1);
                    assert_eq!(client.wait_stats().deadline_checks, 1);
                }
                Empty => {
                    assert!(matches!(result, Err(Error::Timeout)));
                    assert_eq!(client.wait_stats().deadline_checks, 1);
                }
                Terminal => assert!(matches!(
                    result,
                    Err(Error::PeerDown(PeerDown::Terminal {
                        core: 1,
                        state: CoreState::Panicked,
                        reason: 5
                    }))
                )),
                Restarted => assert!(matches!(result, Err(Error::PeerDown(PeerDown::Restarted)))),
            }
        }
    }

    #[test]
    fn direct_client_discards_stale_flagged_and_posted_replies() {
        let direct = Direct::new();
        let mut client = direct.open().unwrap();
        assert!(matches!(client.call(&7, BUDGET), Err(Error::Timeout)));
        client.post(&8).unwrap();
        direct.hook(|_, _, _, requests, replies| {
            for (item, wake) in [(7, true), (8, false), (9, true)] {
                assert_eq!(requests.pop_request(), Ok(Some((item, wake))));
                replies.push(&item).unwrap();
            }
        });
        assert_eq!(client.call(&9, BUDGET).unwrap(), 9);
        fake_doorbell::clear_hook();
        assert_eq!(client.rx.tail(), 3);
    }

    #[test]
    fn reserved_rpc_replies_do_not_force_a_second_request_wake() {
        use shm::wake::{CREDIT_SEQ, CREDIT_WAIT};
        let direct = Direct::with_caps(IRQ_RPC_CAPS | rp1_proto::wake::CREDIT_WAKE);
        let mut client = direct.open().unwrap();
        assert!(client.tx.credit.is_none());
        assert!(client.rx.credit.is_none());
        for value in [1, 2, 3] {
            client.post(&value).unwrap();
        }

        let mut first = true;
        direct.hook(move |link, up, _, requests, replies| {
            if std::mem::take(&mut first) {
                for value in 1..=4 {
                    assert_eq!(requests.pop_request().unwrap().unwrap().0, value);
                    replies.push(&value).unwrap();
                }
                up.write(CREDIT_WAIT, 1);
            } else {
                assert_eq!(link.read(UP + shm::TAIL), 4);
                assert_eq!(requests.pop_request().unwrap().unwrap().0, 5);
                replies.push(&5).unwrap();
            }
        });
        assert_eq!(client.call(&4, BUDGET).unwrap(), 4);
        assert_eq!(direct.link().read(UP + CREDIT_SEQ), 0);
        assert_eq!(client.call(&5, BUDGET).unwrap(), 5);
        fake_doorbell::clear_hook();
        assert_eq!(client.rx.tail(), 5);
    }

    /// A disconnect or restart confirmed while the reply ticket is armed ends the call without
    /// cancelling the ticket: BAR2 may be gone, or its words may belong to the next boot. A
    /// reopen retires the arm.
    #[test]
    fn a_confirmed_disconnect_leaves_the_armed_reply_ticket_alone() {
        for (window_lost, error) in [(true, "PeerDown(LinkDown)"), (false, "PeerDown(Restarted)")] {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            let armed = Rc::new(std::cell::Cell::new(0));
            let seen = armed.clone();
            direct.hook(move |link, _, _, requests, _| {
                let ticket = link.read(UP + RX_WAIT);
                if ticket & 1 == 0 {
                    assert_eq!(requests.pop_request(), Ok(Some((7, true))));
                    return;
                }
                seen.set(ticket);
                if window_lost {
                    link.write(link::SHM_STATUS, link::SHM_WINDOW_LOST);
                } else {
                    link.write(status::EPOCH, 4);
                }
            });
            // The session check of `Firmware::session` fails after the call.
            let link = direct.link();
            let result = client.call(&7, BUDGET);
            fake_doorbell::clear_hook();
            assert_eq!(format!("{:?}", result.unwrap_err()), error);
            assert_eq!(armed.get() & 1, 1);
            assert_eq!(
                link.read(UP + RX_WAIT),
                armed.get(),
                "cancelled the ticket after {error}"
            );
        }
    }

    #[test]
    fn direct_client_reopen_forces_pending_request_after_validating_generation() {
        let direct = Direct::new();
        let mut client = direct.open().unwrap();
        client.tx.inner.push_request(&7, true).unwrap();
        drop(client);
        assert_eq!(direct.link().read(DOWN + shm::HEAD), 1);
        assert_eq!(direct.page.read(DOORBELL), 0);
        direct.link().write(link::SHM_GENERATION, 4);
        assert!(matches!(
            direct.open(),
            Err(Error::PeerDown(PeerDown::Restarted))
        ));
        assert_eq!(direct.page.read(DOORBELL), 0);
        direct.link().write(UP + RX_WAIT, 7);
        direct.link().write(UP + RPC_WAIT_HEAD, 1);
        assert!(matches!(
            direct.open(),
            Err(Error::PeerDown(PeerDown::Restarted))
        ));
        assert_eq!(direct.page.read(DOORBELL), 0);
        assert_eq!(direct.link().read(UP + RX_WAIT), 7);
        direct.link().write(link::SHM_GENERATION, 2);
        fake_doorbell::hook({
            let link = direct.link();
            move || assert_eq!(link.read(UP + RX_WAIT), 8)
        });
        let _client = direct.open().unwrap();
        fake_doorbell::clear_hook();
        assert_eq!(direct.page.read(DOORBELL), 1 << 27);
    }

    /// An unknown request route is refused before an exited client's arm is retired.
    #[test]
    fn an_unknown_request_route_refuses_the_client_before_any_store() {
        use crate::tests::trace::{self, Op};
        let mut direct = Direct::new();
        let session = direct.rig.fw.session().unwrap();
        let mut bytes = direct.rig.fw.note.clone();
        let link = Note::parse(&bytes)
            .unwrap()
            .get(rp1_proto::note::LINK)
            .unwrap();
        let kind = link.value.as_ptr() as usize - bytes.as_ptr() as usize + 4 + 16 + 3;
        bytes[kind] = 2;
        let crc = rp1_proto::note::crc32(&bytes[32..]);
        bytes[20..24].copy_from_slice(&crc.to_le_bytes());
        direct.rig.fw = firmware(bytes, Some(session));
        direct.link().write(UP + RX_WAIT, 7);
        shm::take_store_count();
        trace::start(None);
        let result = direct.open_any();
        let log = trace::stop();
        assert!(matches!(result, Err(Error::Unsupported)));
        assert!(log.iter().all(|&(_, op, _)| op == Op::Read), "{log:?}");
        assert_eq!(shm::take_store_count(), 0);
        assert_eq!(direct.link().read(UP + RX_WAIT), 7);
    }

    /// The PCIe accesses of a direct RPC, traced around the request doorbell.
    mod scan {
        use super::*;
        use crate::tests::trace::{self, Op};
        use rp1_proto::wake::mailbox;
        use std::cell::Cell;

        /// Reads after the request doorbell in the order the client makes them while no
        /// reply is present: the four liveness reads, the window again after the intake,
        /// then the cores again before arming. The client looks for the reply after the
        /// fourth, the sixth and the eighth.
        const AFTER_DOORBELL: [&str; 8] = [
            "R SHM_STATUS",
            "R EPOCH",
            "R core0 STATE",
            "R core1 STATE",
            "R SHM_STATUS",
            "R EPOCH",
            "R core0 STATE",
            "R core1 STATE",
        ];

        /// `link` and `page`: the bases of the link page and the doorbell page.
        fn name((link, page): (usize, usize), (base, op, offset): trace::Access) -> String {
            let op = match op {
                Op::Read => "R",
                Op::Write => "W",
            };
            let what = if base == page {
                match offset {
                    DOORBELL => "doorbell".into(),
                    o if o == DOORBELL - 0x2000 => "doorbell readback".into(),
                    o => format!("page {o:#x}"),
                }
            } else if base == link {
                let block = |core: usize, field| status::BLOCKS[core] + field;
                match offset {
                    link::SHM_STATUS => "SHM_STATUS".into(),
                    link::SHM_GENERATION => "SHM_GENERATION".into(),
                    status::EPOCH => "EPOCH".into(),
                    status::ABI => "ABI".into(),
                    mailbox::BOOT_EPOCH => "BOOT_EPOCH".into(),
                    o if o == UP + RPC_WAIT_HEAD => "RPC_WAIT_HEAD".into(),
                    o if o == block(0, status::STATE) => "core0 STATE".into(),
                    o if o == block(1, status::STATE) => "core1 STATE".into(),
                    o if o == block(0, status::REASON) => "core0 REASON".into(),
                    o if o == block(1, status::REASON) => "core1 REASON".into(),
                    o => format!("link {o:#x}"),
                }
            } else {
                format!("{base:#x}+{offset:#x}")
            };
            format!("{op} {what}")
        }

        /// One `call` traced from its start; `peer` acts as RP1 at each request force.
        fn traced_call(
            direct: &Direct,
            client: &mut Client<u32, u32>,
            hook: Option<trace::Hook>,
        ) -> (Result<u32>, Vec<String>) {
            // A down peer invalidates the session.
            let bases = (direct.link().ptr() as usize, direct.page.ptr() as usize);
            trace::start(hook);
            let result = client.call(&7, BUDGET);
            let log = trace::stop();
            fake_doorbell::clear_hook();
            let log = log.into_iter().map(|access| name(bases, access)).collect();
            (result, log)
        }

        /// The link-page reads after the first request doorbell.
        fn reads_after_doorbell(log: &[String]) -> Vec<&str> {
            let doorbell = log.iter().position(|a| a == "R doorbell readback").unwrap();
            log[doorbell + 1..].iter().map(String::as_str).collect()
        }

        /// A ready reply is taken only at a look, after every liveness read before it.
        #[test]
        fn a_ready_reply_waits_for_the_liveness_reads_before_the_next_look() {
            // (reads before the reply is published, reads the call makes in all)
            for (published_after, made) in [
                (0, 4),
                (1, 4),
                (2, 4),
                (3, 4),
                (4, 4),
                (5, 6),
                (6, 6),
                (7, 8),
                (8, 8),
            ] {
                let direct = Direct::new();
                let mut client = direct.open().unwrap();
                let (mut requests, replies) = direct.rig.server();
                let replies = Rc::new(RefCell::new(replies));
                // Counts the client's reads from the force on; publishes after the given one.
                let reads = Rc::new(Cell::new(None));
                let publish = {
                    let (reads, replies) = (reads.clone(), replies.clone());
                    move || {
                        if reads.get() == Some(published_after) {
                            replies.borrow_mut().push(&7).unwrap();
                        }
                    }
                };
                fake_doorbell::hook({
                    let (reads, publish) = (reads.clone(), publish.clone());
                    move || {
                        assert_eq!(requests.pop_request(), Ok(Some((7, true))));
                        reads.set(Some(0));
                        publish();
                    }
                });
                let hook = Box::new(move |(_, op, _): trace::Access| {
                    if let (Op::Read, Some(n)) = (op, reads.get()) {
                        reads.set(Some(n + 1));
                        publish();
                    }
                });
                let (result, log) = traced_call(&direct, &mut client, Some(hook));
                assert_eq!(result.unwrap(), 7, "published after {published_after}");
                assert_eq!(
                    reads_after_doorbell(&log),
                    AFTER_DOORBELL[..made],
                    "published after {published_after}"
                );
                assert_eq!(client.wait_stats(), Default::default());
                assert_eq!(client.rx.tail(), 1);
            }
        }

        #[derive(Clone, Copy, Debug)]
        enum Down {
            Core0,
            Core1,
            WindowLost,
            Epoch,
            Header,
        }

        /// What the call returns and reads when `down` happens right after the request
        /// doorbell, with no reply and with the matching reply already published. A down
        /// peer takes precedence over a ready reply: the call fails before any sleep, with
        /// the same error and reads, and leaves the reply in the ring (its TAIL in link SRAM
        /// unchanged).
        #[test]
        fn a_down_peer_ends_the_call_before_any_sleep_even_with_a_ready_reply() {
            use Down::*;
            let publish = [
                "R BOOT_EPOCH",
                "R ABI",
                "R EPOCH",
                "R SHM_STATUS",
                "R core1 STATE",
                "R SHM_GENERATION",
                "W doorbell",
                "R doorbell readback",
            ];
            for ((down, error, after), ready) in [
                (
                    Core0,
                    "PeerDown(Terminal { core: 0, state: Panicked, reason: 5 })",
                    &[
                        "R SHM_STATUS",
                        "R EPOCH",
                        "R core0 STATE",
                        "R core0 REASON",
                        "R ABI",
                        "R EPOCH",
                    ][..],
                ),
                (
                    Core1,
                    "PeerDown(Terminal { core: 1, state: Panicked, reason: 5 })",
                    &[
                        "R SHM_STATUS",
                        "R EPOCH",
                        "R core0 STATE",
                        "R core1 STATE",
                        "R core1 REASON",
                        "R ABI",
                        "R EPOCH",
                    ][..],
                ),
                (WindowLost, "PeerDown(LinkDown)", &["R SHM_STATUS"][..]),
                (
                    Epoch,
                    "PeerDown(Restarted)",
                    &["R SHM_STATUS", "R EPOCH"][..],
                ),
                (
                    Header,
                    "PeerDown(Restarted)",
                    &["R SHM_STATUS", "R EPOCH"][..],
                ),
            ]
            .into_iter()
            .flat_map(|case| [(case, false), (case, true)])
            {
                let direct = Direct::new();
                let mut client = direct.open().unwrap();
                let (mut requests, mut replies) = direct.rig.server();
                let (link, rx) = (direct.link(), direct.link());
                let header = direct.rig.fw.session().unwrap()._map.clone();
                fake_doorbell::hook(move || {
                    let link = &link;
                    assert_eq!(requests.pop_request(), Ok(Some((7, true))));
                    if ready {
                        replies.push(&7).unwrap();
                    }
                    let panic = |core: usize| {
                        let block = status::BLOCKS[core];
                        link.write(block + status::REASON, 5);
                        link.write(block + status::STATE, CoreState::Panicked.word());
                    };
                    match down {
                        Core0 => panic(0),
                        Core1 => panic(1),
                        WindowLost => link.write(link::SHM_STATUS, link::SHM_WINDOW_LOST),
                        Epoch => link.write(status::EPOCH, 4),
                        // A new session generation in the DDR header.
                        Header => header.write(12, header.read(12).wrapping_add(2)),
                    }
                });
                let (result, log) = traced_call(&direct, &mut client, None);
                let case = format!("{down:?} ready={ready}");
                assert_eq!(format!("{:?}", result.unwrap_err()), error, "{case}");
                assert_eq!(log[..publish.len()], publish, "{case}");
                assert_eq!(log[publish.len()..], *after, "{case}");
                assert_eq!(client.wait_stats(), Default::default(), "{case}");
                assert_eq!(rx.read(UP + RX_WAIT) & 1, 0, "{case}");
                assert_eq!(client.rx.tail(), 0, "{case}");
                assert_eq!(rx.read(UP + shm::TAIL), 0, "{case}");
                assert_eq!(direct.rig.up.read(shm::HEAD), u32::from(ready), "{case}");
            }
        }

        /// A reply that needs the IRQ: every check before the arm.
        #[test]
        fn the_arm_path_keeps_every_check() {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            let mut deferred = None;
            direct.hook(move |link, up, irq, requests, replies| {
                let ticket = link.read(UP + RX_WAIT);
                if ticket & 1 == 0 {
                    deferred = Some(requests.pop_request().unwrap().unwrap().0);
                    return;
                }
                replies.push(&deferred.take().unwrap()).unwrap();
                up.write(RX_SEQ, ticket);
                irq.pulse();
            });
            let (result, log) = traced_call(&direct, &mut client, None);
            assert_eq!(result.unwrap(), 7);
            assert_eq!(
                log,
                [
                    "R BOOT_EPOCH",
                    "R ABI",
                    "R EPOCH",
                    "R SHM_STATUS",
                    "R core1 STATE",
                    "R SHM_GENERATION",
                    "W doorbell",
                    "R doorbell readback",
                ]
                .into_iter()
                .chain(AFTER_DOORBELL)
                .chain([
                    "W RPC_WAIT_HEAD",
                    "R SHM_GENERATION",
                    "W doorbell",
                    "R doorbell readback",
                    "R SHM_STATUS",
                    "R EPOCH",
                    "R core0 STATE",
                    "R core1 STATE",
                ])
                .collect::<Vec<_>>()
            );
            let stats = client.wait_stats();
            assert_eq!((stats.sleeps, stats.woken), (1, 1));
        }

        /// An armed call that fails on its own (here a corrupt reply) checks the window again
        /// before it cancels the ticket. The window is lost after the wake's checks passed:
        /// the call returns its own error and leaves the ticket alone.
        #[test]
        fn a_failed_armed_call_checks_the_window_before_cancelling() {
            let direct = Direct::new();
            let mut client = direct.open().unwrap();
            let armed = Rc::new(Cell::new(0));
            let seen = armed.clone();
            let up_data = direct.rig.up.clone();
            direct.hook(move |link, up, irq, requests, replies| {
                let ticket = link.read(UP + RX_WAIT);
                if ticket & 1 == 0 {
                    assert_eq!(requests.pop_request(), Ok(Some((7, true))));
                    return;
                }
                seen.set(ticket);
                replies.push(&7).unwrap();
                // A sequence number no writer produces for index 0.
                up_data.write(shm::CONTROL_SIZE, 5);
                up.write(RX_SEQ, ticket);
                irq.pulse();
            });
            // The window goes at the core check after the wake (the only one after the
            // second doorbell).
            let (link, page) = (direct.link(), direct.page.ptr() as usize);
            let core1 = status::BLOCKS[1] + status::STATE;
            let mut doorbells = 0;
            let hook = Box::new(move |(base, op, offset): trace::Access| {
                if (base, op, offset) == (page, Op::Write, DOORBELL) {
                    doorbells += 1;
                }
                if doorbells == 2 && (op, offset) == (Op::Read, core1) && base != page {
                    link.write(link::SHM_STATUS, link::SHM_WINDOW_LOST);
                }
            });
            let rx = direct.link();
            let (result, _) = traced_call(&direct, &mut client, Some(hook));
            assert!(
                matches!(result, Err(Error::Shm(shm::Error::Corrupt))),
                "{result:?}"
            );
            assert_eq!(armed.get() & 1, 1);
            assert_eq!(rx.read(UP + RX_WAIT), armed.get());
        }
    }
}

#[test]
fn an_invalid_pair_names_itself_and_the_fault() {
    let fault = |rings: &[(&str, u8, bool)], rpcs: &[&str], rpc| {
        let bytes = named_note([None; 2], rings, rpcs, 1);
        match pair::<u32, u32>(Note::parse(&bytes).unwrap(), "ping", rpc) {
            Err(Error::InvalidPair { name, reason }) if name == "ping" => reason,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        fault(&[("ping-dn", 2, false)], &[], false),
        PairFault::MissingRing
    );
    assert_eq!(fault(&[], &["ping"], true), PairFault::MissingRing);
    assert_eq!(
        fault(&[("ping-dn", 1, false), ("ping-up", 2, false)], &[], false),
        PairFault::Cores
    );
}

#[test]
fn rpc_checks_both_ids_and_sizes_before_mapping_or_storing() {
    use rp1_proto::note::{SHM_REGION, crc32};
    use sha2::{Digest, Sha256};

    for direction in 0..2 {
        for offset in [20, 28, 44] {
            let mut bytes = named_note([None; 2], RINGS, &["ping"], 1);
            let region = Note::parse(&bytes)
                .unwrap()
                .records()
                .map(std::result::Result::unwrap)
                .filter(|r| r.kind == SHM_REGION)
                .nth(direction)
                .unwrap()
                .value;
            let base = region.as_ptr() as usize - bytes.as_ptr() as usize;
            match offset {
                // Both 4 and 8 bytes fit the same slot.
                20 => bytes[base + 20] = 8,
                28 => bytes[base + 28] ^= 1,
                _ => {
                    let end = base + region.len();
                    bytes[end - 3..end].copy_from_slice(b"New");
                }
            }
            let crc = crc32(&bytes[32..]);
            bytes[20..24].copy_from_slice(&crc.to_le_bytes());
            let digest = Sha256::digest(&bytes).into();
            let session =
                crate::tests::session_with_digest(rp1_proto::wake::LATCHED_WAKE, &digest).0;
            let fw = firmware(bytes, Some(session));
            shm::take_store_count();
            let result = fw.open_pair::<u32, u32>("ping", true, |_, r| {
                assert_eq!(offset, 44, "mapped a mismatched endpoint");
                Ok(anon(r.ddr_len as usize))
            });
            if offset == 44 {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(Error::WrongEndpoint)));
                assert_eq!(shm::take_store_count(), 0);
            }
        }
    }
}
