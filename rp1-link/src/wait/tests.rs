use super::*;
use crate::{Server, mmio::fake, notify::Doorbell};
use core::cell::Cell;
use rp1_proto::{LINK_START, link, shm, wake::mailbox};

const END: Deadline = Deadline::at(timer::Instant::from_ticks(10_000));
const TIMEOUT: WaitError = WaitError::Timer(timer::Error::Timeout);
type Bell = Doorbell<27, 1>;

struct Driver<F> {
    between: F,
    reached: bool,
}

impl<F: FnMut(usize)> WaitDriver for Driver<F> {
    fn run<T>(
        &mut self,
        _: Deadline,
        mut probe: impl FnMut(bool) -> Option<T>,
    ) -> Result<T, timer::Error> {
        for (step, final_probe) in [false, false, true].into_iter().enumerate() {
            (self.between)(step);
            if let Some(result) = probe(final_probe) {
                self.reached = final_probe;
                return Ok(result);
            }
        }
        Err(timer::Error::Timeout)
    }

    fn reached(&self, _: Deadline) -> bool {
        self.reached
    }
}

fn driver<F: FnMut(usize)>(between: F) -> Driver<F> {
    Driver {
        between,
        reached: false,
    }
}

fn set_session(generation: u32) {
    let base = LINK_START as usize;
    fake::set(base + link::SHM_STATUS, link::SHM_READY);
    fake::set(base + link::SHM_GENERATION, generation);
    fake::set(base + mailbox::BOOT_EPOCH, 4);
}

fn ring_bell() {
    fake::set(0x400d_0114, 1 << 27);
    unsafe { Bell::new() }.ack_and_signal();
}

#[repr(align(8))]
struct Memory {
    data: [u32; 128],
    ctrl: [u32; 32],
}

impl Memory {
    fn new() -> Self {
        Self {
            data: [0; 128],
            ctrl: [0; 32],
        }
    }

    fn parts(&mut self) -> (*mut u8, *mut u8) {
        (self.data.as_mut_ptr().cast(), self.ctrl.as_mut_ptr().cast())
    }

    fn rings(&mut self, depth: u32) -> (shm::RingTx<u32>, shm::RingRx<u32>) {
        let (data, ctrl) = self.parts();
        unsafe {
            (
                shm::RingTx::attach(data, 512, ctrl, 128, depth, shm::Overflow::Reject).unwrap(),
                shm::RingRx::attach(data, 512, ctrl, 128, depth, shm::Overflow::Reject).unwrap(),
            )
        }
    }
}

#[test]
fn ring_receive_wait_ready_first_then_data_published_between_probes() {
    set_session(2);
    let mut down = Memory::new();
    let (mut peer, ring) = down.rings(4);
    let (data, ctrl) = down.parts();
    let mut rx = RingRx::open(
        ring,
        unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, true) }.unwrap(),
    )
    .unwrap();
    peer.push(&11).unwrap();
    assert_eq!(
        rx.wait_with(&mut driver(|step| assert_eq!(step, 0)), END),
        Ok(())
    );
    assert_eq!(rx.recv(), Ok(Some(11)));
    assert_eq!(down.ctrl[shm::wake::RX_WAIT / 4] & 1, 0);

    assert_eq!(
        rx.wait_with(
            &mut driver(|step| {
                if step == 1 {
                    let arm = unsafe { ctrl.add(shm::wake::RX_WAIT).cast::<u32>().read_volatile() };
                    assert_eq!(arm & 1, 1);
                    peer.push(&12).unwrap();
                }
            }),
            END,
        ),
        Ok(())
    );
    assert_eq!(rx.recv(), Ok(Some(12)));
}

#[test]
fn writer_wait_and_send_classify_deadline_and_loss() {
    for (publish, wake, expected) in [
        (false, false, Err(TIMEOUT)),
        (true, false, Err(WaitError::NotifyLost)),
        (true, true, Ok(())),
    ] {
        set_session(2);
        let mut up = Memory::new();
        let (mut ring, mut peer) = up.rings(1);
        ring.push(&3).unwrap();
        let (data, ctrl) = up.parts();
        let mut tx = RingTx::new(ring, unsafe { HostIrq::attach(data, ctrl, true) }.unwrap());
        let mut final_probe = driver(|step| {
            if step == 2 && publish {
                assert_eq!(peer.pop(), Ok(Some(3)));
                if wake {
                    ring_bell();
                }
            }
        });
        assert_eq!(tx.wait_writable_with(&mut final_probe, END), expected);
        assert_eq!(up.data[shm::wake::CREDIT_WAIT / 4] & 1, 0);
        if publish && wake {
            assert_eq!(tx.send_until_with(&4, &mut final_probe, END), Err(TIMEOUT));
            assert_eq!(peer.pop(), Ok(None));
            assert_eq!(tx.send_until_with(&5, &mut driver(|_| {}), END), Ok(()));
            assert_eq!(peer.pop(), Ok(Some(5)));
        }
    }
}

#[test]
fn direct_server_timeout_after_full_is_distinct_from_lost_request_force() {
    for (request, wake, expected) in [
        (false, false, Err(TIMEOUT)),
        (true, false, Err(WaitError::NotifyLost)),
        (true, true, Ok(0)),
    ] {
        set_session(2);
        let mut up = Memory::new();
        let mut down = Memory::new();
        let (tx, mut replies) = up.rings(1);
        let (mut requests, rx) = down.rings(1);
        let (up_data, up_ctrl) = up.parts();
        let (down_data, down_ctrl) = down.parts();
        let mut server = Server::new(
            RingTx::new(
                tx,
                unsafe { HostIrq::attach(up_data, up_ctrl, false) }.unwrap(),
            ),
            RingRx::open(
                rx,
                unsafe { WakeDoorbell::<27, 1>::attach(down_data, down_ctrl, true, false) }
                    .unwrap(),
            )
            .unwrap(),
        );
        requests.push_request(&11, false).unwrap();
        assert_eq!(server.serve(8, |n| n), Ok(crate::Progress::More));
        assert_eq!(
            server.serve(8, |_| unreachable!()),
            Ok(crate::Progress::Idle)
        );
        let mut context = driver(|step| {
            if step == 2 {
                assert_eq!(replies.pop(), Ok(Some(11)));
                if request {
                    requests.push_request(&12, false).unwrap();
                }
                if wake {
                    ring_bell();
                }
            }
        });
        let mut endpoints = [&mut server as &mut dyn Waitable];
        assert_eq!(wait_any_with(&mut context, END, &mut endpoints), expected);
        assert_eq!(up.data[shm::wake::CREDIT_WAIT / 4], 0);
        assert_eq!(down.ctrl[shm::wake::CREDIT_SEQ / 4], 0);
    }
}

#[test]
fn wait_any_prefers_ready_on_entry_and_checks_stale_endpoints() {
    struct Endpoint(Cell<Result<bool, Error>>);
    impl sealed::Ready for Endpoint {
        fn ready(&self) -> Result<bool, Error> {
            self.0.get()
        }
    }
    impl Waitable for Endpoint {}

    let mut a = Endpoint(Cell::new(Ok(false)));
    let mut b = Endpoint(Cell::new(Ok(true)));
    let mut context = driver(|step| assert_eq!(step, 0));
    assert_eq!(
        wait_any_with(&mut context, END, &mut [&mut a, &mut b]),
        Ok(1)
    );
    a.0.set(Err(Error::LinkLost));
    assert_eq!(
        wait_any_with(&mut context, END, &mut [&mut b, &mut a]),
        Err(WaitError::Link(Error::LinkLost))
    );
    assert_eq!(
        wait_any_with(&mut context, END, &mut []),
        Err(WaitError::Unsupported)
    );
}

#[test]
fn rx_wait_rejects_generation_change_before_rechecking() {
    set_session(2);
    let mut down = Memory::new();
    let (mut peer, ring) = down.rings(1);
    let (data, ctrl) = down.parts();
    let mut rx = RingRx::open(
        ring,
        unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, false) }.unwrap(),
    )
    .unwrap();
    assert_eq!(
        rx.wait_with(
            &mut driver(|step| {
                if step == 1 {
                    peer.push(&77).unwrap();
                    set_session(4);
                }
            }),
            END,
        ),
        Err(WaitError::Link(Error::LinkLost)),
    );
    assert_eq!(down.ctrl[shm::wake::RX_WAIT / 4] & 1, 1);
}

#[test]
fn full_poll_reply_ring_rearms_irq_rpc_requests() {
    set_session(2);
    let mut up = Memory::new();
    let mut down = Memory::new();
    let (tx, mut replies) = up.rings(1);
    let (mut requests, rx) = down.rings(1);
    let (data, ctrl) = down.parts();
    let mut publisher = unsafe {
        shm::wake::Words::rx(data, ctrl)
            .publisher(crate::generated::wake_session().unwrap(), LiveSession)
    }
    .unwrap();
    let mut server = Server::new(
        RingTx::new(tx, crate::notify::Poll),
        RingRx::open(
            rx,
            unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, false) }.unwrap(),
        )
        .unwrap(),
    );

    requests.push(&23).unwrap();
    assert_eq!(publisher.publish(|| {}), Ok(true));
    assert_eq!(server.serve(1, |value| value), Ok(crate::Progress::More));
    assert_eq!(
        server.serve(1, |_| unreachable!()),
        Ok(crate::Progress::Idle)
    );
    assert_eq!(replies.pop(), Ok(Some(23)));

    requests.push(&42).unwrap();
    assert_eq!(publisher.publish(|| {}), Ok(true));
    assert_eq!(server.serve(1, |value| value), Ok(crate::Progress::More));
    assert_eq!(replies.pop(), Ok(Some(42)));
}

#[test]
fn server_reserves_space_before_pop_and_caps_each_slice_at_eight() {
    set_session(2);
    let mut up = Memory::new();
    let mut down = Memory::new();
    let (mut tx, mut replies) = up.rings(16);
    let (mut requests, rx) = down.rings(16);
    let (up_data, up_ctrl) = up.parts();
    let (down_data, down_ctrl) = down.parts();
    assert_eq!(tx.push_slice(&[23; 16]), 16);
    let mut server = Server::new(
        RingTx::new(
            tx,
            unsafe { HostIrq::attach(up_data, up_ctrl, false) }.unwrap(),
        ),
        RingRx::open(
            rx,
            unsafe { WakeDoorbell::<27, 1>::attach(down_data, down_ctrl, true, false) }.unwrap(),
        )
        .unwrap(),
    );
    for value in 0..16 {
        requests.push_request(&value, false).unwrap();
    }
    assert_eq!(
        server.serve(16, |_| unreachable!()),
        Ok(crate::Progress::Idle)
    );
    assert_eq!(down.ctrl[shm::TAIL / 4], 0);
    assert_eq!(replies.pop_into(&mut [0; 16]), Ok(16));
    assert_eq!(server.serve(16, |value| value), Ok(crate::Progress::More));
    assert_eq!(down.ctrl[shm::TAIL / 4], 8);
    for value in 0..8 {
        assert_eq!(replies.pop(), Ok(Some(value)));
    }
    assert_eq!(replies.pop(), Ok(None));
}

#[test]
fn final_probe_can_use_another_endpoints_doorbell() {
    struct Other<'a>(&'a Cell<bool>);
    impl sealed::Ready for Other<'_> {
        fn ready(&self) -> Result<bool, Error> {
            Ok(self.0.get())
        }
    }
    impl Waitable for Other<'_> {}

    let idle = Cell::new(false);
    let ready = Cell::new(false);
    let mut endpoints = [&mut Other(&idle) as &mut dyn Waitable, &mut Other(&ready)];
    let mut context = driver(|step| {
        if step == 2 {
            ready.set(true);
            ring_bell();
        }
    });
    assert_eq!(wait_any_with(&mut context, END, &mut endpoints), Ok(1));
}

#[test]
fn ring_probe_rechecks_ready_after_committing_the_arm() {
    set_session(2);
    let scope = crate::generated::wake_session().unwrap();
    let mut down = Memory::new();
    let (data, ctrl) = down.parts();
    let words = unsafe { shm::wake::Words::rx(data, ctrl) };
    let mut ticket = unsafe { words.waiter(scope, LiveSession) }.unwrap();
    let calls = Cell::new(0);
    let ready = || {
        calls.set(calls.get() + 1);
        let arm = unsafe { ctrl.add(shm::wake::RX_WAIT).cast::<u32>().read_volatile() };
        assert_eq!(arm, u32::from(calls.get() == 2));
        calls.get() == 2
    };
    assert_eq!(
        probe(&mut ticket, &ready, &mut false, false, doorbell_events()),
        Ok(true)
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(down.ctrl[shm::wake::RX_WAIT / 4], 2);
}

/// The final probe looks for a spent ticket even without a doorbell event: a spend whose
/// doorbell has not been recorded yet, with its data hidden from the first look (an overwrite
/// `head` read mid-wrap), is found by the look under the replacement ticket, as late data.
#[test]
fn final_probe_rechecks_under_a_ticket_spent_without_an_event() {
    set_session(2);
    let scope = crate::generated::wake_session().unwrap();
    let mut down = Memory::new();
    let (data, ctrl) = down.parts();
    let words = unsafe { shm::wake::Words::rx(data, ctrl) };
    let mut ticket = unsafe { words.waiter(scope, LiveSession) }.unwrap();
    ticket.arm().unwrap();
    // The spend: Linux committed the arm as seq, with no doorbell event recorded yet.
    unsafe {
        let arm = ctrl.add(shm::wake::RX_WAIT).cast::<u32>().read_volatile();
        data.add(shm::wake::RX_SEQ)
            .cast::<u32>()
            .write_volatile(arm);
    }
    let calls = Cell::new(0);
    let ready = || {
        calls.set(calls.get() + 1);
        calls.get() == 2
    };
    assert_eq!(
        probe(&mut ticket, &ready, &mut true, true, doorbell_events()),
        Err(WaitError::NotifyLost)
    );
    assert_eq!(calls.get(), 2);
}

/// Linux's `Publisher::publish` for the RX words at `data`/`ctrl`: commit the odd arm as seq
/// unless it is already there, and ring the doorbell.
fn publish(data: *mut u8, ctrl: *mut u8) -> bool {
    let word = |base: *mut u8, offset| unsafe { base.add(offset).cast::<u32>() };
    let arm = unsafe { word(ctrl, shm::wake::RX_WAIT).read_volatile() };
    let seq = word(data, shm::wake::RX_SEQ);
    if arm & 1 == 0 || unsafe { seq.read_volatile() } == arm {
        return false;
    }
    unsafe { seq.write_volatile(arm) };
    ring_bell();
    true
}

#[test]
fn ring_receive_wait_rearms_a_ticket_spent_without_data() {
    set_session(2);
    let mut down = Memory::new();
    let (mut peer, ring) = down.rings(4);
    let (data, ctrl) = down.parts();
    let mut rx = RingRx::open(
        ring,
        unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, true) }.unwrap(),
    )
    .unwrap();
    let mut published = [false; 2];
    let result = rx.wait_with(
        &mut driver(|step| match step {
            // A publication whose data the waiter does not see: an overwrite `head` read
            // mid-wrap, or a doorbell for nothing new.
            1 => published[0] = publish(data, ctrl),
            2 => {
                peer.push(&13).unwrap();
                published[1] = publish(data, ctrl);
            }
            _ => {}
        }),
        END,
    );
    assert_eq!(published, [true, true], "the waiter kept a spent ticket");
    assert_eq!(result, Ok(()));
    assert_eq!(rx.recv(), Ok(Some(13)));
}

/// The MMIO accesses of a receive wait whose first probe finds the ring empty and arms, and
/// whose second probe (the fake driver runs no WFE; the peer pushes and rings in between)
/// finds the data, so that a check on the normal path cannot creep in: neither probe looks
/// for a spent ticket.
#[test]
fn a_normal_receive_wait_pins_its_accesses() {
    set_session(2);
    let mut down = Memory::new();
    let (mut peer, ring) = down.rings(4);
    let (data, ctrl) = down.parts();
    let mut rx = RingRx::open(
        ring,
        unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, true) }.unwrap(),
    )
    .unwrap();
    fake::trace_reads();
    fake::take();
    let mut waited = std::vec::Vec::new();
    let result = rx.wait_with(
        &mut driver(|step| {
            if step == 1 {
                waited.extend(fake::take());
                peer.push(&13).unwrap();
                assert!(publish(data, ctrl));
                fake::take();
            }
        }),
        END,
    );
    waited.extend(fake::take());
    assert_eq!(result, Ok(()));
    // Five session checks of the link page (status, boot epoch, generation): the empty probe
    // and its arm, then the ready probe and its acknowledge and cancel. Ring words are memory
    // here and not traced.
    let base = LINK_START as usize;
    let check = [
        fake::Access::Read(base + link::SHM_STATUS),
        fake::Access::Read(base + mailbox::BOOT_EPOCH),
        fake::Access::Read(base + link::SHM_GENERATION),
    ];
    assert_eq!(waited, check.repeat(5));
}

/// Linux publishes request A and stalls before it samples the RX arm. `respond` takes A and
/// arms ticket T on the now-empty ring; Linux then commits seq = T and rings for A, which is
/// already handled. `wait_any` must not keep the spent T: request B finds seq == T and would
/// send no doorbell. Both orders: the doorbell for A lands before `wait_any` (its event is
/// consumed by the time the wait starts) or during it.
#[test]
fn wait_any_rearms_a_service_ticket_spent_without_data() {
    for before_entry in [true, false] {
        set_session(2);
        let mut up = Memory::new();
        let mut down = Memory::new();
        let (tx, mut replies) = up.rings(4);
        let (mut requests, rx) = down.rings(4);
        let (up_data, up_ctrl) = up.parts();
        let (down_data, down_ctrl) = down.parts();
        let mut channel = crate::Channel {
            tx: RingTx::new(
                tx,
                unsafe { HostIrq::attach(up_data, up_ctrl, false) }.unwrap(),
            ),
            rx: RingRx::open(
                rx,
                unsafe { WakeDoorbell::<27, 1>::attach(down_data, down_ctrl, false, true) }
                    .unwrap(),
            )
            .unwrap(),
        };
        requests.push(&11).unwrap();
        // Handles A, then arms T on the empty ring and rescans.
        assert_eq!(channel.respond(8, |n: u32| n), Ok(crate::Progress::Idle));
        assert_eq!(replies.pop(), Ok(Some(11)));
        assert_eq!(down.ctrl[shm::wake::RX_WAIT / 4] & 1, 1, "no ticket armed");
        let mut published = [!before_entry || publish(down_data, down_ctrl), false];
        let mut context = driver(|step| match step {
            0 if !before_entry => published[0] = publish(down_data, down_ctrl),
            1 => {
                requests.push(&12).unwrap();
                published[1] = publish(down_data, down_ctrl);
            }
            _ => {}
        });
        let mut endpoints = [&mut channel as &mut dyn Waitable];
        let result = wait_any_with(&mut context, END, &mut endpoints);
        assert_eq!(
            published,
            [true, true],
            "before_entry={before_entry}: the service kept a spent ticket"
        );
        assert_eq!(result, Ok(0));
    }
}

/// Linux's `publish` of reply credit for the TX words at `data`/`ctrl`: commit the odd credit
/// arm as seq unless it is already there, and ring the doorbell.
fn publish_credit(data: *mut u8, ctrl: *mut u8) -> bool {
    let word = |base: *mut u8, offset| unsafe { base.add(offset).cast::<u32>() };
    let arm = unsafe { word(data, shm::wake::CREDIT_WAIT).read_volatile() };
    let seq = word(ctrl, shm::wake::CREDIT_SEQ);
    if arm & 1 == 0 || unsafe { seq.read_volatile() } == arm {
        return false;
    }
    unsafe { seq.write_volatile(arm) };
    ring_bell();
    true
}

/// The reply ring is full, so `respond` arms credit ticket T. Linux commits a credit it took
/// for an earlier pop to T and rings, while the ring is still full. `wait_any` must not keep
/// the spent T: Linux's next pop finds seq == T and would send no doorbell.
#[test]
fn wait_any_rearms_a_reply_credit_ticket_spent_without_space() {
    set_session(2);
    let mut up = Memory::new();
    let mut down = Memory::new();
    let (tx, mut replies) = up.rings(4);
    let (mut requests, rx) = down.rings(8);
    let (up_data, up_ctrl) = up.parts();
    let (down_data, down_ctrl) = down.parts();
    let mut channel = crate::Channel {
        tx: RingTx::new(
            tx,
            unsafe { HostIrq::attach(up_data, up_ctrl, true) }.unwrap(),
        ),
        rx: RingRx::open(
            rx,
            unsafe { WakeDoorbell::<27, 1>::attach(down_data, down_ctrl, false, true) }.unwrap(),
        )
        .unwrap(),
    };
    for n in 0..5 {
        requests.push(&n).unwrap();
    }
    // Four replies fill the reply ring with a request left over; the next call arms credit.
    assert_eq!(channel.respond(8, |n: u32| n), Ok(crate::Progress::More));
    assert_eq!(channel.respond(8, |n: u32| n), Ok(crate::Progress::Idle));
    assert_eq!(
        up.data[shm::wake::CREDIT_WAIT / 4] & 1,
        1,
        "no credit ticket armed"
    );
    // An earlier credit, committed to T while the ring is still full.
    assert!(publish_credit(up_data, up_ctrl));
    let mut published = false;
    let mut context = driver(|step| {
        if step == 1 {
            assert_eq!(replies.pop(), Ok(Some(0)));
            published = publish_credit(up_data, up_ctrl);
        }
    });
    let mut endpoints = [&mut channel as &mut dyn Waitable];
    let result = wait_any_with(&mut context, END, &mut endpoints);
    assert!(published, "the service kept a spent credit ticket");
    assert_eq!(result, Ok(0));
}

/// PERSTn lands after the notifier attached and before its initial arm: the open must report
/// the loss, so that a generated initializer stops before it attaches the next endpoint.
#[test]
fn an_initial_arm_that_observes_window_loss_fails_the_open() {
    set_session(2);
    let mut down = Memory::new();
    let (_peer, ring) = down.rings(4);
    let (data, ctrl) = down.parts();
    let wake = unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, false, true) }.unwrap();
    fake::set(
        LINK_START as usize + link::SHM_STATUS,
        link::SHM_WINDOW_LOST,
    );
    assert!(matches!(RingRx::open(ring, wake), Err(Error::LinkLost)));
}
