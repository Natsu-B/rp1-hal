use super::*;
use crate::{CoreState, Mapping, tests::anon};
use rp1_proto::{
    shm,
    wake::{self, LATCHED_WAKE, mailbox},
};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

thread_local! {
    /// How far this thread's deadline clock is ahead of `Instant::now()`.
    static CLOCK_AHEAD: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// The deadline clock of `WaitSet` in tests: real time, plus what [`advance_clock`] added.
pub(super) fn now() -> Instant {
    Instant::now() + CLOCK_AHEAD.with(std::cell::Cell::get)
}

/// Move this thread's deadline clock forward by `by`: a deadline passes without a sleep.
fn advance_clock(by: Duration) {
    CLOCK_AHEAD.with(|ahead| ahead.set(ahead.get() + by));
}

struct Rig {
    session: Rc<Session>,
    peer: UnixStream,
    rx: [RingRx<u32>; 2],
    tx: [shm::RingTx<u32>; 2],
}

const OFFSETS: [usize; 2] = [0x100, 0x200];

impl Rig {
    fn new() -> Self {
        let (session, mut peer) = crate::tests::session_with_caps(LATCHED_WAKE);
        let mut int = [0; 4];
        peer.read_exact(&mut int).unwrap();
        assert_eq!(u32::from_ne_bytes(int), 1);
        let (a, tx_a) = Self::endpoint(&session, OFFSETS[0]);
        let (b, tx_b) = Self::endpoint(&session, OFFSETS[1]);
        Self {
            session,
            peer,
            rx: [a, b],
            tx: [tx_a, tx_b],
        }
    }

    fn endpoint(session: &Rc<Session>, offset: usize) -> (RingRx<u32>, shm::RingTx<u32>) {
        Self::endpoint_on(session, offset, shm::Overflow::Reject, anon(4096))
    }

    fn endpoint_on(
        session: &Rc<Session>,
        offset: usize,
        overflow: shm::Overflow,
        data: Rc<Mapping>,
    ) -> (RingRx<u32>, shm::RingTx<u32>) {
        let ctrl = unsafe { session.link.ptr().add(offset) };
        let len = shm::ring_body_size(4, 4).unwrap();
        let inner =
            unsafe { shm::RingRx::attach(data.ptr(), len, ctrl, 128, 4, overflow) }.unwrap();
        let tx = unsafe { shm::RingTx::attach(data.ptr(), len, ctrl, 128, 4, overflow) }.unwrap();
        let ticket = crate::link_wake::ring_waiter(session, unsafe {
            shm::wake::Words::rx(data.ptr(), ctrl)
        })
        .unwrap();
        let rx = RingRx {
            inner,
            ticket: Some(ticket),
            credit: None,
            ctrl_offset: offset,
            core: 1,
            spin: Duration::ZERO,
            stats: Default::default(),
            _map: data,
            session: session.clone(),
        };
        (rx, tx)
    }
}

fn control(link: &Mapping, index: usize, offset: usize) -> u32 {
    link.read(OFFSETS[index] + offset)
}

#[test]
fn expires_after_one_linux_block_without_periodic_checks() {
    let mut rig = Rig::new();
    let now = Instant::now();
    let end = now + Duration::from_millis(30);
    assert!(matches!(rig.rx[0].wait_until(end), Err(Error::Timeout)));
    assert!(Instant::now() >= end);
    assert_eq!(
        rig.rx[0].wait_stats(),
        crate::WaitStats {
            sleeps: 1,
            deadline_checks: 1,
            ..Default::default()
        }
    );
    assert_eq!(control(&rig.session.link, 0, shm::wake::RX_WAIT), 2);
    assert_eq!(rig.session.link.read(mailbox::WAIT), 2);
}

#[test]
fn one_merged_count_scans_every_receiver_and_acks_only_current_observed_tickets() {
    let Rig {
        session,
        mut peer,
        rx: [mut a, mut b],
        tx: [mut tx_a, mut tx_b],
    } = Rig::new();
    let a_map = a._map.clone();
    let b_map = b._map.clone();
    let mut endpoints: [&mut dyn Waitable; 2] = [&mut a, &mut b];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(2))
            .unwrap(),
        WaitState::Armed
    );
    peer.write_all(&77u32.to_ne_bytes()).unwrap();
    // First return was spurious. The same tickets remain armed.
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Armed);
    let mut command = [0; 4];
    peer.read_exact(&mut command).unwrap();
    assert_eq!(u32::from_ne_bytes(command), 1);
    assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 1);
    assert_eq!(control(&session.link, 1, shm::wake::RX_WAIT), 1);
    assert_eq!(session.link.read(mailbox::WAIT), 1);

    tx_a.push(&1).unwrap();
    a_map.write(shm::wake::RX_SEQ, 1);
    peer.write_all(&78u32.to_ne_bytes()).unwrap();
    // B commits while masked. A's queued count is the only count the fake
    // kernel exposes, even after the re-enable.
    tx_b.push(&2).unwrap();
    b_map.write(shm::wake::RX_SEQ, 1);
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    peer.read_exact(&mut command).unwrap();
    assert_eq!(u32::from_ne_bytes(command), 1);
    assert_eq!(control(&session.link, 0, shm::wake::RX_ACK), 1);
    assert_eq!(control(&session.link, 1, shm::wake::RX_ACK), 1);
    assert_eq!(session.link.read(mailbox::ACK), 0);
    drop(wait);
    assert_eq!(a.try_recv().unwrap(), Some(1));
    assert_eq!(b.try_recv().unwrap(), Some(2));
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut b];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(2))
            .unwrap(),
        WaitState::Armed
    );
    assert_eq!(control(&session.link, 1, shm::wake::RX_WAIT), 3);
    tx_b.push(&3).unwrap();
    b_map.write(shm::wake::RX_SEQ, 5);
    peer.write_all(&79u32.to_ne_bytes()).unwrap();
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    assert_eq!(control(&session.link, 1, shm::wake::RX_ACK), 1);
}

#[test]
fn deadline_distinguishes_a_queued_hint_from_lost_delivery_and_terminal() {
    for queued in [false, true] {
        let Rig {
            session,
            mut peer,
            mut rx,
            mut tx,
        } = Rig::new();
        let map = rx[0]._map.clone();
        let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
        let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
        let end = Instant::now() + Duration::from_millis(30);
        assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
        tx[0].push(&9).unwrap();
        map.write(shm::wake::RX_SEQ, 1);
        if queued {
            peer.write_all(&2u32.to_ne_bytes()).unwrap();
        }
        std::thread::sleep(end.saturating_duration_since(Instant::now()));
        // ppoll may report timeout while the IRQ thread commits a count.
        let result = wait.dispatch(0);
        if queued {
            assert!(matches!(result, Ok(WaitState::Ready(0))));
        } else {
            assert!(matches!(result, Err(Error::NotifyLost)));
        }
        drop(wait);
        assert_eq!(rx[0].try_recv().unwrap(), Some(9));
    }

    let Rig {
        session,
        peer: _peer,
        mut rx,
        mut tx,
        ..
    } = Rig::new();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_millis(30);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    tx[0].push(&11).unwrap();
    let block = rp1_proto::status::BLOCKS[1];
    session.link.write(block + rp1_proto::status::REASON, 5);
    session
        .link
        .write(block + rp1_proto::status::STATE, CoreState::Panicked.word());
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    assert!(matches!(
        wait.dispatch(0),
        Err(Error::PeerDown(PeerDown::Terminal {
            core: 1,
            state: CoreState::Panicked,
            reason: 5
        }))
    ));
    assert_eq!(session.link.read(mailbox::ACK), 0);
}

/// An endpoint whose cancel fails.
struct FailCancel<'a>(&'a mut RingRx<u32>);
impl Waitable for FailCancel<'_> {}
impl crate::sealed::Waitable for FailCancel<'_> {
    fn check(&self) -> Result<()> {
        crate::sealed::Waitable::check(self.0)
    }
    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.0.irq_endpoint(session)
    }
    fn core(&self) -> u8 {
        crate::sealed::Waitable::core(self.0)
    }
    fn available(&self) -> u32 {
        crate::sealed::Waitable::available(self.0)
    }
    fn arm(&mut self) -> Result<()> {
        self.0.arm()
    }
    fn acknowledge(&mut self) -> Result<()> {
        self.0.acknowledge()
    }
    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        self.0.acknowledge_and_cancel()
    }
    fn cancel(&mut self) -> Result<()> {
        crate::sealed::Waitable::cancel(self.0)?;
        Err(Error::Unsupported)
    }
    fn rearm_if_spent(&mut self) -> Result<bool> {
        self.0.rearm_if_spent()
    }
    fn stats(&mut self) -> &mut crate::WaitStats {
        self.0.stats()
    }
}

/// Late data without its count is `NotifyLost`, but a cleanup that fails outranks it, as it
/// outranks a ready result.
#[test]
fn a_failed_cleanup_outranks_late_data() {
    let Rig {
        session,
        peer: _peer,
        mut rx,
        mut tx,
    } = Rig::new();
    let map = rx[0]._map.clone();
    let mut failing = FailCancel(&mut rx[0]);
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut failing];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_millis(30);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    tx[0].push(&9).unwrap();
    map.write(shm::wake::RX_SEQ, 1);
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    let result = wait.dispatch(0);
    assert!(matches!(result, Err(Error::Unsupported)), "{result:?}");
    drop(wait);
    assert_eq!(rx[0].try_recv().unwrap(), Some(9));
}

#[test]
fn drop_disarms_only_owned_tickets_and_a_restart_blocks_stale_cleanup() {
    let Rig {
        session,
        rx: [mut a, mut b],
        peer: _peer,
        ..
    } = Rig::new();
    let mut ea: [&mut dyn Waitable; 1] = [&mut a];
    let mut eb: [&mut dyn Waitable; 1] = [&mut b];
    let end = Instant::now() + Duration::from_secs(2);
    let mut wait = WaitSet::new(session.clone(), &mut ea).unwrap();
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    assert!(matches!(
        WaitSet::new(session.clone(), &mut eb).unwrap().prepare(end),
        Err(Error::Busy)
    ));
    let b_stale_arm = 17;
    session
        .link
        .write(OFFSETS[1] + shm::wake::RX_WAIT, b_stale_arm);
    drop(wait);
    assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 2);
    assert_eq!(control(&session.link, 1, shm::wake::RX_WAIT), b_stale_arm);

    let mut wait = WaitSet::new(session.clone(), &mut ea).unwrap();
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    session._map.write(12, 4);
    session.link.write(OFFSETS[0] + shm::wake::RX_WAIT, 19);
    session.link.write(mailbox::WAIT, 21);
    assert!(matches!(
        wait.dispatch(0),
        Err(Error::PeerDown(PeerDown::Restarted))
    ));
    drop(wait);
    assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 19);
    assert_eq!(control(&session.link, 0, shm::wake::RX_ACK), 0);
    assert_eq!(session.link.read(mailbox::WAIT), 21);
}

#[test]
fn preexisting_work_and_an_explicit_poll_endpoint() {
    let mut rig = Rig::new();
    rig.tx[0].push(&41).unwrap();
    assert!(rig.rx[0].wait_until(Instant::now()).is_ok());
    assert_eq!(rig.rx[0].try_recv().unwrap(), Some(41));
    assert_eq!(rig.rx[0].wait_stats(), Default::default());
    assert_eq!(control(&rig.session.link, 0, shm::wake::RX_WAIT), 0);

    rig.rx[1].ticket = None;
    let mut endpoints: [&mut dyn Waitable; 2] = {
        let [a, b] = &mut rig.rx;
        [a, b]
    };
    assert!(matches!(
        WaitSet::new(rig.session.clone(), &mut endpoints),
        Err(Error::Unsupported)
    ));
    rig.tx[1].push(&42).unwrap();
    assert!(rig.rx[1].wait_until(Instant::now()).is_ok());
    assert_eq!(rig.rx[1].try_recv().unwrap(), Some(42));
}

#[test]
fn restart_scope_is_bound_to_both_boot_and_ddr_generation() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.session.generation().unwrap(),
        wake::Session::new(2, 2).unwrap().generation()
    );
    rig.session.link.write(mailbox::BOOT_EPOCH, 4);
    assert!(matches!(
        rig.rx[0].wait_until(Instant::now()),
        Err(Error::PeerDown(PeerDown::Restarted))
    ));
    assert_eq!(control(&rig.session.link, 0, shm::wake::RX_WAIT), 0);
}

type PollHook = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;

thread_local! {
    static BEFORE_POLL: PollHook = const { std::cell::RefCell::new(None) };
}

pub(super) fn run_before_poll() {
    if let Some(hook) = BEFORE_POLL.with(|hook| hook.take()) {
        hook();
    }
}

#[test]
fn commit_between_first_scan_and_arm_is_seen_before_blocking() {
    let Rig {
        session,
        mut rx,
        tx: [mut tx, _],
        peer: _peer,
    } = Rig::new();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    wait.before_arm = Some(Box::new(move || {
        assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 0);
        tx.push(&47).unwrap();
    }));
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(1))
            .unwrap(),
        WaitState::Ready(0)
    );
    drop(wait);
    assert_eq!(rx[0].try_recv().unwrap(), Some(47));
}

#[test]
fn a_ready_receiver_does_not_ack_an_unready_receiver() {
    let Rig {
        session,
        mut peer,
        rx: [mut a, mut b],
        tx: [mut tx, _],
    } = Rig::new();
    let a_data = a._map.clone();
    let b_data = b._map.clone();
    let mut endpoints: [&mut dyn Waitable; 2] = [&mut a, &mut b];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(1))
            .unwrap(),
        WaitState::Armed
    );
    tx.push(&47).unwrap();
    a_data.write(shm::wake::RX_SEQ, 1);
    b_data.write(shm::wake::RX_SEQ, 1);
    peer.write_all(&2u32.to_ne_bytes()).unwrap();
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    assert_eq!(control(&session.link, 0, shm::wake::RX_ACK), 1);
    assert_eq!(control(&session.link, 1, shm::wake::RX_ACK), 0);
}

#[test]
fn unrelated_pipe_rearms_neither_ticket_then_link_and_deadline_dispatch() {
    let Rig {
        session,
        mut peer,
        mut rx,
        mut tx,
    } = Rig::new();
    let (mut camera, mut frames) = std::io::pipe().unwrap();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_secs(1);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    let mut fds = [wait.as_fd().as_raw_fd(), camera.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    frames.write_all(&[1]).unwrap();
    poll_until(&mut fds, Some(end)).unwrap();
    assert_eq!((fds[0].revents, fds[1].revents), (0, libc::POLLIN));
    assert_eq!(wait.dispatch(fds[0].revents).unwrap(), WaitState::Armed);
    assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 1);
    camera.read_exact(&mut [0; 1]).unwrap();

    tx[0].push(&47).unwrap();
    peer.write_all(&2u32.to_ne_bytes()).unwrap();
    poll_until(&mut fds, Some(end)).unwrap();
    assert_eq!(wait.dispatch(fds[0].revents).unwrap(), WaitState::Ready(0));
    drop(wait);
    assert_eq!(rx[0].try_recv().unwrap(), Some(47));

    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session, &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_millis(30);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    poll_until(&mut fds, Some(end)).unwrap();
    assert_eq!((fds[0].revents, fds[1].revents), (0, 0));
    assert!(matches!(wait.dispatch(0), Err(Error::Timeout)));
}

#[test]
fn recv_and_rpc_return_data_at_the_deadline_without_a_count() {
    let Rig {
        session,
        peer: _peer,
        rx: [mut a, b],
        tx: [mut tx_a, mut tx_b],
    } = Rig::new();
    BEFORE_POLL.with(|hook| hook.replace(Some(Box::new(move || tx_a.push(&47).unwrap()))));
    assert_eq!(a.recv(Duration::from_millis(30)).unwrap(), 47);
    assert_eq!(a.wait_stats().late, 1);

    let data = anon(4096);
    let ctrl = anon(4096);
    let len = shm::ring_body_size(4, 4).unwrap();
    let inner =
        unsafe { shm::RingTx::attach(data.ptr(), len, ctrl.ptr(), 128, 4, shm::Overflow::Reject) }
            .unwrap();
    let tx = crate::RingTx {
        inner,
        doorbell: None,
        publisher: None,
        credit: None,
        poll: false,
        core: 1,
        stats: Default::default(),
        _map: data,
        session,
    };
    let mut client = crate::Client::new(tx, b, 4, false).unwrap();
    BEFORE_POLL.with(|hook| hook.replace(Some(Box::new(move || tx_b.push(&48).unwrap()))));
    assert_eq!(client.call(&7, Duration::from_millis(30)).unwrap(), 48);
    assert_eq!(client.wait_stats().late, 1);
}

#[test]
fn solicited_reply_retires_its_ticket_before_the_mailbox_is_armed() {
    let Rig {
        session,
        mut rx,
        tx: [mut tx, _],
        peer: _peer,
    } = Rig::new();
    let data = rx[0]._map.clone();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    wait.rpc = true;
    wait.before_arm = Some(Box::new(move || {
        tx.push(&23).unwrap();
    }));
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(1))
            .unwrap(),
        WaitState::Ready(0)
    );
    assert_eq!(session.link.read(mailbox::WAIT), 0);
    assert_eq!(control(&session.link, 0, shm::wake::RX_WAIT), 2);
    assert_eq!(control(&session.link, 0, shm::wake::RX_ACK), 0);
    assert_eq!(data.read(shm::wake::RX_SEQ), 0);
}

#[test]
fn writable_credit_wait_distinguishes_delivery_from_deadline_and_reopens() {
    use shm::wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT, Words};

    let rig = Rig::new();
    let data = rig.session.link.clone();
    let offset = 0x300;
    let base = unsafe { data.ptr().add(offset) };
    let ctrl = anon(4096);
    let ctrl_ptr = ctrl.ptr();
    let len = shm::ring_body_size(4, 4).unwrap();
    let overflow = shm::Overflow::Reject;
    let words = unsafe { Words::credit(base, ctrl_ptr) };
    let make_tx = || crate::RingTx {
        inner: unsafe { shm::RingTx::attach(base, len, ctrl_ptr, 128, 4, overflow) }.unwrap(),
        doorbell: None,
        publisher: None,
        credit: Some(crate::link_wake::ring_waiter(&rig.session, words).unwrap()),
        poll: false,
        core: 1,
        stats: Default::default(),
        _map: ctrl.clone(),
        session: rig.session.clone(),
    };
    let mut reader = unsafe { shm::RingRx::attach(base, len, ctrl_ptr, 128, 4, overflow) }.unwrap();
    let publisher = crate::link_wake::ring_publisher(&rig.session, words).unwrap();
    let mut tx = make_tx();
    assert_eq!(tx.send_slice(&[4, 5, 6, 7]).unwrap(), 4);
    assert!(matches!(
        tx.send(&8),
        Err(Error::Shm(rp1_proto::shm::Error::Full))
    ));

    assert!(matches!(
        tx.wait_writable_until(Instant::now() + Duration::from_millis(10)),
        Err(Error::Timeout)
    ));
    let canceled = data.read(offset + CREDIT_WAIT);
    assert_ne!(canceled, 0);
    assert_eq!(canceled & 1, 0);
    assert_eq!(data.read(offset + CREDIT_ACK), 0);
    assert_eq!(tx.wait_stats().sleeps, 1);

    // An exiting process can leave an odd arm on a still-full ring.
    tx.credit.as_mut().unwrap().arm().unwrap();
    let inherited = data.read(offset + CREDIT_WAIT);
    assert_eq!(inherited & 1, 1);
    drop(tx);
    let mut tx = make_tx();
    assert_eq!(tx.free(), 0);
    assert_eq!(data.read(offset + CREDIT_WAIT), inherited);

    let credit_release =
        |mut reader: shm::RingRx<u32>, mut publisher, value, mut signal: UnixStream, deliver| {
            let data = data.clone();
            let ctrl = ctrl.clone();
            Box::new(move || {
                let arm = data.read(offset + CREDIT_WAIT);
                assert!(arm > inherited);
                assert_eq!(arm & 1, 1);
                assert_eq!(reader.pop().unwrap(), Some(value));
                assert!(reader.publish_credit(&mut publisher).unwrap());
                assert_eq!(ctrl.read(CREDIT_SEQ), arm);
                if deliver {
                    signal.write_all(&1u32.to_ne_bytes()).unwrap();
                }
            })
        };
    BEFORE_POLL.with(|hook| {
        hook.replace(Some(credit_release(
            reader,
            publisher,
            4,
            rig.peer.try_clone().unwrap(),
            true,
        )));
    });
    tx.send_until(&8, Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert!(tx.wait_stats().woken > 0);
    assert_eq!(
        data.read(offset + CREDIT_ACK),
        data.read(offset + CREDIT_WAIT) - 1
    );
    assert_eq!(tx.free(), 0);

    reader = unsafe { shm::RingRx::attach(base, len, ctrl_ptr, 128, 4, overflow) }.unwrap();
    let publisher = crate::link_wake::ring_publisher(&rig.session, words).unwrap();
    BEFORE_POLL.with(|hook| {
        hook.replace(Some(credit_release(
            reader,
            publisher,
            5,
            rig.peer.try_clone().unwrap(),
            false,
        )));
    });
    let error = tx.send_until(&9, Instant::now() + Duration::from_millis(10));
    assert!(matches!(error, Err(Error::NotifyLost)), "{error:?}");
    assert_eq!(tx.free(), 1);
    let mut reader = unsafe { shm::RingRx::attach(base, len, ctrl_ptr, 128, 4, overflow) }.unwrap();
    let mut remaining = [0; 4];
    assert_eq!(reader.pop_into(&mut remaining).unwrap(), 3);
    assert_eq!(&remaining[..3], &[6, 7, 8]);
}

#[test]
fn supervisor_invalidates_an_armed_session_without_acknowledging_work() {
    let Rig {
        session,
        mut rx,
        tx: [mut tx, _],
        peer: _peer,
    } = Rig::new();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(1))
            .unwrap(),
        WaitState::Armed
    );
    let arm = session.link.read(mailbox::WAIT);
    assert_eq!(arm & 1, 1);
    tx.push(&42).unwrap();
    assert!(matches!(
        wait.dispatch_supervisor(),
        Err(Error::PeerDown(PeerDown::Supervisor))
    ));
    assert_eq!(session.link.read(mailbox::WAIT), arm);
    assert_eq!(session.link.read(mailbox::ACK), 0);
    drop(wait);
    assert!(matches!(
        rx[0].try_recv(),
        Err(Error::PeerDown(PeerDown::Supervisor))
    ));
}

#[test]
fn credit_epoch_switch_rejects_old_stores_even_with_a_matching_new_ticket() {
    use crate::link_wake;
    use rp1_proto::note::{ShmKind, ShmRegion};
    use shm::wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT, Words};
    use wake::BootEpoch;

    let Rig {
        session: old, peer, ..
    } = Rig::new();
    let region = ShmRegion {
        kind: ShmKind::RingToRp1,
        core: 2,
        notify_irq: true,
        overwrite: false,
        ddr_offset: 128,
        ddr_len: 128,
        sram_offset: 0x300,
        sram_len: 192,
        elem_size: 4,
        depth: 4,
        type_id: <u32 as Message>::TYPE_ID,
        name: "credit",
        type_name: "u32",
    };
    let link = &old.link;
    let header = &old._map;
    let offset = usize::from(region.sram_offset);
    let words = unsafe {
        Words::credit(
            link.ptr().add(offset),
            header.ptr().add(region.ddr_offset as usize),
        )
    };
    let make_tx = |session: Rc<Session>| crate::RingTx {
        inner: unsafe {
            shm::RingTx::attach(
                link.ptr().add(offset),
                192,
                header.ptr().add(region.ddr_offset as usize),
                128,
                4,
                shm::Overflow::Reject,
            )
        }
        .unwrap(),
        doorbell: None,
        publisher: None,
        credit: Some(link_wake::ring_waiter(&session, words).unwrap()),
        poll: false,
        core: 1,
        stats: Default::default(),
        _map: header.clone(),
        session,
    };

    let mut previous_tx = make_tx(old.clone());
    assert_eq!(previous_tx.send_slice(&[1, 2, 3, 4]).unwrap(), 4);
    let previous = previous_tx.credit.as_mut().unwrap();
    previous.arm().unwrap();
    let mut publisher = link_wake::ring_publisher(&old, words).unwrap();
    assert!(publisher.publish(|| {}).unwrap());
    assert!(previous.acknowledge().unwrap());
    assert_eq!(previous_tx.free(), 0);

    let next = BootEpoch::new(4).unwrap();
    link.write(mailbox::BOOT_EPOCH, next.word());
    link.write(rp1_proto::status::EPOCH, next.word());
    let init = unsafe { shm::HeaderInit::begin(header.ptr(), next) }.unwrap();
    // Startup clears indices and slots before the header commits the next scope.
    link.write(offset, 0);
    let scope =
        unsafe { init.publish(link.ptr(), &[region], &[0; 32], 0, LATCHED_WAKE, || Ok(())) }
            .unwrap();
    assert_eq!(scope.generation(), 2);
    let seq = region.ddr_offset as usize + CREDIT_SEQ;
    assert_eq!(
        (
            link.read(offset + CREDIT_WAIT),
            header.read(seq),
            link.read(offset + CREDIT_ACK)
        ),
        (0, 0, 0)
    );
    let new = Rc::new(Session {
        header: unsafe { shm::Header::open(header.ptr(), &[0; 32], scope, LATCHED_WAKE) }.unwrap(),
        wake: link_wake::WakeSession::new(old.wake.listener.clone(), link, scope, LATCHED_WAKE)
            .unwrap(),
        _map: header.clone(),
        link: link.clone(),
    });
    let mut tx = make_tx(new.clone());
    assert_eq!(tx.send_slice(&[5, 6, 7, 8]).unwrap(), 4);
    let ticket = tx.credit.as_mut().unwrap();
    ticket.arm().unwrap();
    let arm = link.read(offset + CREDIT_WAIT);
    assert_eq!(arm, 1);
    let mut reader = unsafe {
        shm::RingRx::<u32>::attach(
            link.ptr().add(offset),
            192,
            header.ptr().add(region.ddr_offset as usize),
            128,
            4,
            shm::Overflow::Reject,
        )
    }
    .unwrap();
    assert_eq!(reader.pop().unwrap(), Some(5));
    let mut current = link_wake::ring_publisher(&new, words).unwrap();
    assert!(reader.publish_credit(&mut current).unwrap());
    let previous = previous_tx.credit.as_mut().unwrap();
    assert!(matches!(
        previous.acknowledge(),
        Err(wake::SessionError::Restarted)
    ));
    assert!(matches!(
        previous.cancel(),
        Err(wake::SessionError::Restarted)
    ));
    assert!(matches!(
        publisher.publish(|| panic!("stale commit")),
        Err(wake::SessionError::Restarted)
    ));
    assert!(matches!(
        previous_tx.send(&99),
        Err(Error::PeerDown(PeerDown::Restarted))
    ));
    assert_eq!(
        (
            link.read(offset + CREDIT_WAIT),
            header.read(seq),
            link.read(offset + CREDIT_ACK)
        ),
        (arm, arm, 0)
    );
    assert!(ticket.acknowledge().unwrap());
    let mut left = [0; 4];
    assert_eq!(reader.pop_into(&mut left).unwrap(), 3);
    assert_eq!(&left[..3], &[6, 7, 8]);
    drop(peer);
}

/// The mailbox ticket's liveness check sees the lost window first; it is still LinkDown.
#[test]
fn window_loss_seen_by_the_mailbox_arm_is_link_down() {
    for status in [rp1_proto::link::SHM_WINDOW_LOST, u32::MAX] {
        let Rig {
            session,
            peer: _peer,
            mut rx,
            ..
        } = Rig::new();
        let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
        let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
        let link = session.link.clone();
        wait.before_arm = Some(Box::new(move || {
            link.write(rp1_proto::link::SHM_STATUS, status);
        }));
        let result = wait.prepare(Instant::now() + Duration::from_secs(1));
        assert!(
            matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))),
            "{status:#x}: {result:?}"
        );
    }
}

/// RP1's `Publisher::publish` for endpoint `index`: commit the odd arm as seq unless it is
/// already there, and pulse.
fn publish(link: &Mapping, data: &Mapping, index: usize, peer: &mut UnixStream) -> bool {
    let arm = control(link, index, shm::wake::RX_WAIT);
    if arm & 1 == 0 || data.read(shm::wake::RX_SEQ) == arm {
        return false;
    }
    data.write(shm::wake::RX_SEQ, arm);
    peer.write_all(&1u32.to_ne_bytes()).unwrap();
    true
}

#[test]
fn a_publication_without_data_does_not_spend_the_ticket() {
    let Rig {
        session,
        mut peer,
        mut rx,
        mut tx,
    } = Rig::new();
    let data = rx[0]._map.clone();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_millis(200);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    // RP1's `send_slice(&[])` or `flush()` on an empty ring, or an overwrite reader that saw
    // the wrapped `head` before `head_hi`: the ticket's seq is out with no data seen.
    assert!(publish(&session.link, &data, 0, &mut peer));
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Armed);
    tx[0].push(&5).unwrap();
    assert!(
        publish(&session.link, &data, 0, &mut peer),
        "the waiter kept a spent ticket"
    );
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    drop(wait);
    assert_eq!(rx[0].try_recv().unwrap(), Some(5));
}

/// a204's original sequence: an overwrite writer's previous publication spends the ticket, and
/// the next scan reads the wrapped `head` before its `head_hi` and sees no data. The scan
/// replaces the ticket, so the wrapping publication notifies the waiter.
#[test]
fn a_ticket_spent_before_a_split_overwrite_head_is_replaced() {
    let Rig {
        session, mut peer, ..
    } = Rig::new();
    let offset = 0x300;
    let data = anon(4096);
    // Writer and reader at `0:u32::MAX`: empty, one push before the `head` wrap.
    data.write(shm::HEAD, u32::MAX);
    session.link.write(offset + shm::TAIL, u32::MAX);
    let (mut rx, mut tx) =
        Rig::endpoint_on(&session, offset, shm::Overflow::Overwrite, data.clone());
    let ctrl = unsafe { session.link.ptr().add(offset) };
    let mut publisher = crate::link_wake::ring_publisher(&session, unsafe {
        shm::wake::Words::rx(data.ptr(), ctrl)
    })
    .unwrap();
    let mut publish = |peer: &mut UnixStream| {
        let fresh = publisher.publish(|| ()).unwrap();
        if fresh {
            peer.write_all(&1u32.to_ne_bytes()).unwrap();
        }
        fresh
    };
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    let end = Instant::now() + Duration::from_millis(200);
    assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
    // A publication for messages already taken spends the ticket.
    assert!(publish(&mut peer));
    // The next push wraps `head`; the scan runs before `head_hi` is stored.
    tx.push(&5).unwrap();
    data.write(shm::HEAD_HI, 0);
    assert_eq!(data.read(shm::HEAD), 0);
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Armed);
    data.write(shm::HEAD_HI, 1);
    assert!(publish(&mut peer), "the waiter kept a spent ticket");
    assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    drop(wait);
    assert_eq!(rx.try_recv().unwrap(), Some(5));
}

/// Records the endpoint operations a wait performs: each one touches the shared windows.
struct Counting<'a> {
    rx: &'a mut RingRx<u32>,
    ops: Vec<&'static str>,
}
impl Waitable for Counting<'_> {}
impl crate::sealed::Waitable for Counting<'_> {
    fn check(&self) -> Result<()> {
        crate::sealed::Waitable::check(self.rx)
    }
    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.rx.irq_endpoint(session)
    }
    fn core(&self) -> u8 {
        crate::sealed::Waitable::core(self.rx)
    }
    fn available(&self) -> u32 {
        crate::sealed::Waitable::available(self.rx)
    }
    fn arm(&mut self) -> Result<()> {
        self.ops.push("arm");
        self.rx.arm()
    }
    fn acknowledge(&mut self) -> Result<()> {
        self.ops.push("acknowledge");
        self.rx.acknowledge()
    }
    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        self.ops.push("acknowledge_and_cancel");
        self.rx.acknowledge_and_cancel()
    }
    fn cancel(&mut self) -> Result<()> {
        self.ops.push("cancel");
        crate::sealed::Waitable::cancel(self.rx)
    }
    fn rearm_if_spent(&mut self) -> Result<bool> {
        self.ops.push("rearm_if_spent");
        self.rx.rearm_if_spent()
    }
    fn stats(&mut self) -> &mut crate::WaitStats {
        self.rx.stats()
    }
}

/// The ticket operations of an IRQ wait, so that a check on the normal path cannot creep in:
/// arming and the scans before the sleep never look for a spent ticket, and a count with data
/// only acknowledges. Only a count that finds the endpoint empty looks, once.
#[test]
fn a_normal_wait_only_arms_and_acknowledges() {
    let Rig {
        session,
        mut peer,
        mut rx,
        mut tx,
    } = Rig::new();
    let data = rx[0]._map.clone();
    let mut counting = Counting {
        rx: &mut rx[0],
        ops: Vec::new(),
    };
    let end = Instant::now() + Duration::from_millis(200);
    {
        let mut endpoints: [&mut dyn Waitable; 1] = [&mut counting];
        let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
        assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
        tx[0].push(&5).unwrap();
        assert!(publish(&session.link, &data, 0, &mut peer));
        assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Ready(0));
    }
    assert_eq!(counting.ops, ["arm", "acknowledge", "cancel"]);

    // A count with nothing to take: the one place that looks for a spent ticket.
    counting.ops.clear();
    assert_eq!(counting.rx.try_recv().unwrap(), Some(5));
    {
        let mut endpoints: [&mut dyn Waitable; 1] = [&mut counting];
        let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
        assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
        peer.write_all(&1u32.to_ne_bytes()).unwrap();
        assert_eq!(wait.dispatch(libc::POLLIN).unwrap(), WaitState::Armed);
        wait.cancel().unwrap();
    }
    assert_eq!(counting.ops, ["arm", "rearm_if_spent", "cancel"]);
}

/// Completes the writer's `head_hi` when the scan looks for a spent ticket: the writer finishes
/// a wrapping push between the scan's first look and its look under the replacement ticket.
struct FinishWrap<'a> {
    rx: &'a mut RingRx<u32>,
    data: Rc<Mapping>,
}
impl Waitable for FinishWrap<'_> {}
impl crate::sealed::Waitable for FinishWrap<'_> {
    fn check(&self) -> Result<()> {
        crate::sealed::Waitable::check(self.rx)
    }
    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.rx.irq_endpoint(session)
    }
    fn core(&self) -> u8 {
        crate::sealed::Waitable::core(self.rx)
    }
    fn available(&self) -> u32 {
        crate::sealed::Waitable::available(self.rx)
    }
    fn arm(&mut self) -> Result<()> {
        self.rx.arm()
    }
    fn acknowledge(&mut self) -> Result<()> {
        self.rx.acknowledge()
    }
    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        self.rx.acknowledge_and_cancel()
    }
    fn cancel(&mut self) -> Result<()> {
        crate::sealed::Waitable::cancel(self.rx)
    }
    fn rearm_if_spent(&mut self) -> Result<bool> {
        self.data.write(shm::HEAD_HI, 1);
        self.rx.rearm_if_spent()
    }
    fn stats(&mut self) -> &mut crate::WaitStats {
        self.rx.stats()
    }
}

/// At the deadline with no count queued yet, the final scan still looks for a spent ticket:
/// the publication of the previous message spent it, and the scan read the wrapped `head`
/// before `head_hi`. The look under the replacement ticket finds the message as late data.
#[test]
fn the_final_scan_rechecks_under_a_spent_ticket_without_a_count() {
    let Rig {
        session,
        peer: _peer,
        ..
    } = Rig::new();
    let offset = 0x300;
    let data = anon(4096);
    data.write(shm::HEAD, u32::MAX);
    session.link.write(offset + shm::TAIL, u32::MAX);
    let (mut rx, mut tx) =
        Rig::endpoint_on(&session, offset, shm::Overflow::Overwrite, data.clone());
    let ctrl = unsafe { session.link.ptr().add(offset) };
    let mut publisher = crate::link_wake::ring_publisher(&session, unsafe {
        shm::wake::Words::rx(data.ptr(), ctrl)
    })
    .unwrap();
    let mut finish = FinishWrap {
        rx: &mut rx,
        data: data.clone(),
    };
    {
        let mut endpoints: [&mut dyn Waitable; 1] = [&mut finish];
        let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
        let end = Instant::now() + Duration::from_millis(30);
        assert_eq!(wait.prepare(end).unwrap(), WaitState::Armed);
        // The spend's pulse has not produced a count by the deadline.
        assert!(publisher.publish(|| ()).unwrap());
        tx.push(&5).unwrap();
        data.write(shm::HEAD_HI, 0);
        std::thread::sleep(end.saturating_duration_since(Instant::now()));
        let result = wait.dispatch(0);
        assert!(matches!(result, Err(Error::NotifyLost)), "{result:?}");
    }
    assert_eq!(rx.try_recv().unwrap(), Some(5));
}

/// Runs `after_arm` once, right after the endpoint's ticket is armed: arming took the wait past
/// its deadline, and RP1 acts before the scan that follows.
struct ArmPastDeadline<'a> {
    rx: &'a mut RingRx<u32>,
    after_arm: Option<Box<dyn FnOnce()>>,
}
impl Waitable for ArmPastDeadline<'_> {}
impl crate::sealed::Waitable for ArmPastDeadline<'_> {
    fn check(&self) -> Result<()> {
        crate::sealed::Waitable::check(self.rx)
    }
    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.rx.irq_endpoint(session)
    }
    fn core(&self) -> u8 {
        crate::sealed::Waitable::core(self.rx)
    }
    fn available(&self) -> u32 {
        crate::sealed::Waitable::available(self.rx)
    }
    fn arm(&mut self) -> Result<()> {
        self.rx.arm()?;
        if let Some(after_arm) = self.after_arm.take() {
            after_arm();
        }
        Ok(())
    }
    fn acknowledge(&mut self) -> Result<()> {
        self.rx.acknowledge()
    }
    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        self.rx.acknowledge_and_cancel()
    }
    fn cancel(&mut self) -> Result<()> {
        crate::sealed::Waitable::cancel(self.rx)
    }
    fn rearm_if_spent(&mut self) -> Result<bool> {
        self.rx.rearm_if_spent()
    }
    fn stats(&mut self) -> &mut crate::WaitStats {
        self.rx.stats()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum AfterArm {
    /// RP1 publishes data and the ticket; the count is not readable yet.
    Data,
    /// The same, with the count queued.
    Counted,
    /// Nothing happens.
    Quiet,
}

/// The empty first scan passes the deadline check, and arming takes the wait past the
/// deadline. The scan after arming is then the deadline's final scan: it takes a queued count,
/// reports data without one as `NotifyLost` and nothing as `Timeout`, never `Armed`.
#[test]
fn a_deadline_crossed_while_arming_takes_the_final_scan() {
    use AfterArm::*;
    for (rpc, case) in [false, true]
        .into_iter()
        .flat_map(|rpc| [(rpc, Data), (rpc, Counted), (rpc, Quiet)])
    {
        let Rig {
            session,
            mut peer,
            rx: [mut rx, _],
            tx: [mut tx, _],
        } = Rig::new();
        let data = rx._map.clone();
        let link = session.link.clone();
        // Far enough that no scheduling delay reaches it; the hook moves the clock past it.
        let end = now() + Duration::from_secs(3600);
        let mut writer = peer.try_clone().unwrap();
        let mut wrapped = ArmPastDeadline {
            rx: &mut rx,
            after_arm: Some(Box::new(move || {
                advance_clock(end.saturating_duration_since(now()));
                if case == Quiet {
                    return;
                }
                tx.push(&5).unwrap();
                let arm = control(&link, 0, shm::wake::RX_WAIT);
                assert_eq!(arm & 1, 1);
                data.write(shm::wake::RX_SEQ, arm);
                // Without a count, the pulse has not produced a readable one yet.
                if case == Counted {
                    writer.write_all(&1u32.to_ne_bytes()).unwrap();
                }
            })),
        };
        let result = {
            let mut endpoints: [&mut dyn Waitable; 1] = [&mut wrapped];
            let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
            wait.rpc = rpc;
            wait.prepare_wait(Some(end), !rpc)
        };
        let label = format!("rpc {rpc} {case:?}: {result:?}");
        match case {
            // An RPC reply found at the deadline is returned, as by dispatch.
            Data if rpc => assert!(matches!(result, Ok(WaitState::Ready(0))), "{label}"),
            Data => assert!(matches!(result, Err(Error::NotifyLost)), "{label}"),
            Counted => assert!(matches!(result, Ok(WaitState::Ready(0))), "{label}"),
            Quiet => assert!(matches!(result, Err(Error::Timeout)), "{label}"),
        }
        let stats = rx.wait_stats();
        assert_eq!(stats.deadline_checks, 1, "{label}");
        assert_eq!(stats.late, u64::from(case == Data), "{label}");
        assert_eq!(stats.woken, u64::from(case == Counted), "{label}");
        // The count was taken: the listener was enabled again.
        if case == Counted {
            let mut command = [0; 4];
            peer.read_exact(&mut command).unwrap();
            assert_eq!(u32::from_ne_bytes(command), 1);
        }
        assert_eq!(
            rx.try_recv().unwrap(),
            (case != Quiet).then_some(5),
            "{label}"
        );
    }
}

/// A wait that finds the serving core's status block unreadable (all ones: the link is down)
/// ends with `LinkDown` and leaves its tickets alone: no cancel is written after the disconnect
/// is known. External waits, fallback IRQ RPC and IRQ receive all end through this path.
#[test]
fn a_link_lost_at_dispatch_leaves_the_tickets_alone() {
    let Rig {
        session,
        peer: _peer,
        mut rx,
        ..
    } = Rig::new();
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let mut wait = WaitSet::new(session.clone(), &mut endpoints).unwrap();
    assert_eq!(
        wait.prepare(Instant::now() + Duration::from_secs(1))
            .unwrap(),
        WaitState::Armed
    );
    let block = rp1_proto::status::BLOCKS[1];
    session
        .link
        .write(block + rp1_proto::status::STATE, u32::MAX);
    let result = wait.dispatch(0);
    assert!(
        matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))),
        "{result:?}"
    );
    drop(wait);
    assert_eq!(
        control(&session.link, 0, shm::wake::RX_WAIT),
        1,
        "cancelled"
    );
    assert_eq!(session.link.read(mailbox::WAIT), 1, "cancelled the mailbox");
    // The listener is free for the next wait, which reports the same loss.
    let mut endpoints: [&mut dyn Waitable; 1] = [&mut rx[0]];
    let result = WaitSet::new(session.clone(), &mut endpoints)
        .unwrap()
        .prepare(Instant::now() + Duration::from_secs(1));
    assert!(
        matches!(result, Err(Error::PeerDown(PeerDown::LinkDown))),
        "{result:?}"
    );
}
