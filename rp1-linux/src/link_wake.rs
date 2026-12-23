use crate::{
    Error, Firmware, Mapping, PeerDown, Protocol, Result, Session, Wait,
    live::{self, Identity, Scope},
    notify::{
        Doorbell,
        listener::{Listener, poll_flag_error, poll_until},
    },
};
use rp1_proto::{
    self as proto, barrier, link,
    note::LinkWake,
    shm::wake::Words,
    wake::{self, BootEpoch, SessionError, StartupError, mailbox},
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
    time::Instant,
};

pub(crate) mod owner;
use owner::Owner;

type Live<S> = Box<dyn Fn() -> std::result::Result<S, SessionError>>;
pub(crate) type Ticket<S> = proto::shm::wake::Waiter<S, Live<S>>;

pub(crate) struct Profile {
    config: LinkWake,
    epoch: Cell<Option<BootEpoch>>,
    pin: u8,
}

impl Profile {
    pub(crate) fn open(config: LinkWake) -> Result<Self> {
        if config.required_caps & !(wake::IRQ_STARTUP_CAPS | wake::CREDIT_WAKE) != 0 {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            config,
            epoch: Cell::new(None),
            pin: config.startup_doorbell.ok_or(Error::Unsupported)?,
        })
    }

    pub(crate) fn remember_epoch(&self, page: &Mapping) {
        self.epoch
            .set(BootEpoch::new(page.read(proto::status::EPOCH)).ok());
    }

    pub(crate) fn ready(&self, fw: &Firmware, end: Instant, wait: Wait) -> Result<Session> {
        let page = &fw.link;
        let epoch = self.startup_epoch(page)?;
        self.epoch.set(Some(epoch));
        self.check_offer(page, epoch)?;
        let startup = self.join_or_claim(page, epoch, end)?;
        let listener = match wait {
            Wait::Irq => Some(Rc::new(Listener::open_owned(Owner::acquire(
                page,
                owner::LISTENER,
                epoch,
            )?)?)),
            Wait::Poll => None,
        };
        let (scope, caps) = match &startup {
            ControlFlow::Break(ready) => *ready,
            ControlFlow::Continue(owner) => self
                .startup(page, epoch, listener.as_deref(), end, |pin| {
                    Doorbell::open(0, pin)
                })
                .inspect_err(|error| {
                    if error.invalidates_session() {
                        owner.abandon();
                        if let Some(listener) = &listener {
                            listener.abandon();
                        }
                    }
                })?,
        };
        drop(startup);
        let session = Session::open(
            &fw.note,
            fw.index.region_count(),
            &fw.area,
            page,
            scope,
            caps,
            listener,
        )?;
        session.check()?;
        session.check_link_generation()?;
        Ok(session)
    }

    fn join_or_claim(
        &self,
        page: &Rc<Mapping>,
        epoch: BootEpoch,
        end: Instant,
    ) -> Result<ControlFlow<(wake::Session, u32), Owner>> {
        let mut dirty = false;
        let mut rung = false;
        loop {
            if let Some(ready) = self.startup_result(page, epoch)? {
                return Ok(ControlFlow::Break(ready));
            }
            if Instant::now() >= end {
                return Err(if dirty {
                    Error::TakeoverUnproven
                } else {
                    Error::Timeout
                });
            }
            // A dead starter's request may still complete. Never replace it, but ring for it
            // once: the starter may have ended between the store and its own ring.
            if dirty {
                if !rung && live::read(page, link::SHM_REQUEST)? & TAG_MASK == wake::REQUEST_TAG {
                    self.kick(page, epoch, &Doorbell::open(0, self.pin)?)?;
                    rung = true;
                }
            } else {
                match Owner::acquire(page, owner::STARTUP, epoch) {
                    Ok(owner) => return Ok(ControlFlow::Continue(owner)),
                    Err(Error::Busy) => {}
                    Err(Error::TakeoverUnproven) => dirty = true,
                    Err(error) => return Err(error),
                }
            }
            std::thread::sleep(crate::remaining(Some(end), crate::POLL));
        }
    }

    fn startup_epoch(&self, page: &Mapping) -> Result<BootEpoch> {
        let id = Identity::check(page, Scope::Startup, self.epoch.get().map(BootEpoch::word))?;
        Ok(BootEpoch::new(id.epoch)?)
    }

    fn check_offer(&self, page: &Mapping, epoch: BootEpoch) -> Result<()> {
        self.startup_peer(page, epoch)?;
        barrier();
        let offered = live::read(page, mailbox::OFFERED_CAPS)?;
        if offered != self.config.offered_caps
            || (self.config.required_caps | REQUIRED) & !offered != 0
        {
            return Err(Error::Unsupported);
        }
        Ok(())
    }

    fn startup(
        &self,
        page: &Mapping,
        epoch: BootEpoch,
        listener: Option<&Listener>,
        end: Instant,
        doorbell: impl FnOnce(u8) -> Result<Doorbell>,
    ) -> Result<(wake::Session, u32)> {
        let result = || self.startup_result(page, epoch);
        if let Some(ready) = result()? {
            return Ok(ready);
        }
        if Instant::now() >= end {
            return Err(Error::Timeout);
        }
        let doorbell = doorbell(self.pin)?;
        match listener {
            Some(listener) => self.start_irq(page, epoch, listener, end, &doorbell),
            None => self.start_poll(page, epoch, end, &doorbell),
        }
    }

    fn start_poll(
        &self,
        page: &Mapping,
        epoch: BootEpoch,
        end: Instant,
        doorbell: &Doorbell,
    ) -> Result<(wake::Session, u32)> {
        self.publish_request(page, epoch, doorbell)?;
        loop {
            if let Some(ready) = self.startup_result(page, epoch)? {
                return Ok(ready);
            }
            if Instant::now() >= end {
                return Err(Error::Timeout);
            }
            std::thread::sleep(crate::remaining(Some(end), crate::POLL));
        }
    }

    fn start_irq(
        &self,
        page: &Mapping,
        epoch: BootEpoch,
        listener: &Listener,
        end: Instant,
        doorbell: &Doorbell,
    ) -> Result<(wake::Session, u32)> {
        let result = || self.startup_result(page, epoch);
        let live = || ticket_epoch(page, epoch);
        let mut ticket = unsafe { Words::link(page.ptr()).waiter(epoch, live) }
            .map_err(|e| classify_wake_session_error(page, e))?;
        ticket
            .arm_with_verified_readback()
            .map_err(|e| classify_wake_session_error(page, e))?;
        let ready = (|| {
            if let Some(ready) = result()? {
                return Ok(ready);
            }
            if Instant::now() >= end {
                return Err(Error::Timeout);
            }
            self.publish_request(page, epoch, doorbell)?;
            wait_startup(listener, end, result)
        })();
        // A result that invalidates the session leaves the ticket alone (protocol.md §3.4).
        let cleanup = match &ready {
            Err(error) if error.invalidates_session() => Ok(()),
            _ => ticket
                .acknowledge_and_cancel()
                .map_err(|e| classify_wake_session_error(page, e)),
        };
        ready.and_then(|ready| {
            cleanup?;
            Ok(ready)
        })
    }

    fn publish_request(&self, page: &Mapping, epoch: BootEpoch, doorbell: &Doorbell) -> Result<()> {
        Identity::check(page, Scope::Startup, Some(epoch.word()))?;
        let caps = self.config.required_caps
            | REQUIRED
            | (self.config.offered_caps & wake::RPC_REPLY_WAKE);
        page.write(link::SHM_REQUEST, wake::REQUEST_TAG | caps);
        live::read(page, link::SHM_REQUEST)?;
        barrier();
        self.kick(page, epoch, doorbell)
    }

    /// Rings for the posted request, unless this boot has its result.
    fn kick(&self, page: &Mapping, epoch: BootEpoch, doorbell: &Doorbell) -> Result<()> {
        Identity::check(page, Scope::Startup, Some(epoch.word()))?;
        match live::read(page, link::SHM_STATUS)? {
            0 => {
                if doorbell.ring_flushed() == u32::MAX {
                    return Err(Error::PeerDown(PeerDown::LinkDown));
                }
            }
            link::SHM_WINDOW_LOST => return Err(Error::PeerDown(PeerDown::LinkDown)),
            _ => {}
        }
        Ok(())
    }

    fn startup_result(
        &self,
        page: &Mapping,
        epoch: BootEpoch,
    ) -> Result<Option<(wake::Session, u32)>> {
        self.startup_peer(page, epoch)?;
        let status = live::read(page, link::SHM_STATUS)?;
        if status == 0 {
            return Ok(None);
        }
        barrier();
        if status != link::SHM_READY {
            check_epoch(page, epoch)?;
            check_status_epoch(page, epoch)?;
            return Err(rejection(status).unwrap_or(Error::Protocol(Protocol::Status { status })));
        }
        let caps = live::read(page, mailbox::ACCEPTED_CAPS)?;
        let generation = live::read(page, link::SHM_GENERATION)?;
        self.check_startup_peer(page, epoch)?;
        let offered = self.config.offered_caps;
        if caps & !(offered & wake::KNOWN_CAPS) != 0 {
            return Err(Error::Protocol(Protocol::InvalidAcceptance {
                accepted: caps,
                offered,
            }));
        }
        let needed = self.config.required_caps | REQUIRED;
        if caps & needed != needed {
            return Err(Error::Unsupported);
        }
        Ok(Some((wake::Session::new(epoch.word(), generation)?, caps)))
    }

    // A committed failure wins over a later terminal core, after epoch and loss checks.
    fn startup_peer(&self, page: &Mapping, epoch: BootEpoch) -> Result<()> {
        let error = match self.check_startup_peer(page, epoch) {
            Err(error @ Error::PeerDown(PeerDown::Terminal { .. })) => error,
            other => return other,
        };
        barrier();
        let status = live::read(page, link::SHM_STATUS)?;
        barrier();
        check_epoch(page, epoch)?;
        check_status_epoch(page, epoch)?;
        Err(rejection(status).unwrap_or(error))
    }

    fn check_startup_peer(&self, page: &Mapping, epoch: BootEpoch) -> Result<()> {
        check_epoch(page, epoch)?;
        check_status_epoch(page, epoch)?;
        let pcie = page.read(proto::status::PLAT_PCIE);
        let status = page.read(link::SHM_STATUS);
        if matches!(status, link::SHM_WINDOW_LOST | u32::MAX)
            || pcie == u32::MAX
            || matches!(
                proto::status::PcieState::from_word(pcie),
                proto::status::PcieState::Lost { .. }
            )
        {
            return Err(Error::PeerDown(PeerDown::LinkDown));
        }
        // proc0 refuses startup without publishing a result unless the detector is up. Once a
        // result is published the link is established, and a later DetectorOff (a spurious
        // PERSTn storm) leaves it running.
        if status == 0
            && matches!(
                proto::status::PcieState::from_word(pcie),
                proto::status::PcieState::DetectorOff { .. } | proto::status::PcieState::Unknown(_)
            )
        {
            return Err(Error::Startup(StartupError::Initialization));
        }
        crate::check_core(page, 0)?;
        if self.config.owner != 0 {
            crate::check_core(page, self.config.owner)?;
        }
        Ok(())
    }
}

const REQUIRED: u32 = wake::LATCHED_WAKE | wake::STARTUP_WAKE;
/// The half of a startup request that holds [`wake::REQUEST_TAG`].
const TAG_MASK: u32 = 0xffff_0000;

fn rejection(status: u32) -> Option<Error> {
    match status {
        link::SHM_WINDOW_LOST => Some(Error::PeerDown(PeerDown::LinkDown)),
        _ => match StartupError::from_status(status)? {
            StartupError::Timeout => Some(Error::Timeout),
            error => Some(Error::Startup(error)),
        },
    }
}

fn wait_startup<T>(
    listener: &Listener,
    end: Instant,
    mut result: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    if let Some(ready) = result()? {
        return Ok(ready);
    }
    let mut fds = [libc::pollfd {
        fd: listener.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    loop {
        poll_until(&mut fds, Some(end))?;
        let woke = listener.intake();
        let ready = result()?;
        let woke = woke?;
        if let Some(error) = poll_flag_error(fds[0].revents) {
            return Err(error);
        }
        if let Some(ready) = ready {
            return if !woke && Instant::now() >= end {
                Err(Error::NotifyLost)
            } else {
                Ok(ready)
            };
        }
        if Instant::now() >= end {
            return Err(Error::Timeout);
        }
    }
}

impl WakeSession {
    pub(crate) fn new(
        listener: Option<Rc<Listener>>,
        link: &Rc<Mapping>,
        scope: wake::Session,
        caps: u32,
    ) -> Result<WakeSession> {
        let epoch = BootEpoch::new(scope.epoch())?;
        let mailbox = if listener.is_some() {
            let live_link = link.clone();
            let live: Live<BootEpoch> = Box::new(move || ticket_epoch(&live_link, epoch));
            let ticket = unsafe { Words::link(link.ptr()).waiter(epoch, live) }
                .map_err(|e| classify_wake_session_error(link, e))?;
            Some(RefCell::new(ticket))
        } else {
            None
        };
        Ok(WakeSession {
            listener,
            busy: Cell::new(false),
            supervisor_down: Cell::new(false),
            mailbox,
            epoch,
            rpc_reply_wake: caps & wake::RPC_REPLY_WAKE != 0,
            credit_wake: caps & wake::CREDIT_WAKE != 0,
        })
    }
}

pub(crate) struct WakeSession {
    pub(crate) listener: Option<Rc<Listener>>,
    pub(crate) busy: Cell<bool>,
    pub(crate) supervisor_down: Cell<bool>,
    mailbox: Option<RefCell<Ticket<BootEpoch>>>,
    epoch: BootEpoch,
    pub(crate) rpc_reply_wake: bool,
    pub(crate) credit_wake: bool,
}

impl WakeSession {
    pub(crate) fn irq(&self) -> &Listener {
        self.listener
            .as_deref()
            .expect("IRQ endpoint has a listener")
    }

    pub(crate) fn claim_listener(&self) -> Result<impl Drop + '_> {
        if self.busy.replace(true) {
            return Err(Error::Busy);
        }
        Ok(ListenerGuard(&self.busy))
    }

    pub(crate) fn check_terminal_epoch(&self, link: &Mapping) -> Result<()> {
        check_status_epoch(link, self.epoch)
    }

    /// Run `op` on the terminal mailbox ticket, reporting a lost window as LinkDown.
    pub(crate) fn with_mailbox<T>(
        &self,
        link: &Mapping,
        op: impl FnOnce(&mut Ticket<BootEpoch>) -> std::result::Result<T, SessionError>,
    ) -> Result<T> {
        op(&mut self
            .mailbox
            .as_ref()
            .ok_or(Error::Unsupported)?
            .borrow_mut())
        .map_err(|e| classify_wake_session_error(link, e))
    }

    pub(crate) fn check_supervisor(&self) -> Result<()> {
        if self.supervisor_down.get() {
            return Err(Error::PeerDown(PeerDown::Supervisor));
        }
        Ok(())
    }

    pub(crate) fn check_link(&self, link: &Mapping) -> Result<()> {
        self.check_supervisor()?;
        check_epoch(link, self.epoch)?;
        check_status_epoch(link, self.epoch)?;
        Self::check_ready(link)
    }

    pub(crate) fn check_rpc_link(&self, link: &Mapping) -> Result<()> {
        self.check_supervisor()?;
        // Ready was negotiated against this status epoch. The status epoch
        // changes before the records are reset and is the source of BOOT_EPOCH.
        Self::check_ready(link)?;
        check_epoch_word(link.read(proto::status::EPOCH), self.epoch)
    }

    fn check_ready(link: &Mapping) -> Result<()> {
        match link.read(proto::link::SHM_STATUS) {
            proto::link::SHM_READY => Ok(()),
            proto::link::SHM_WINDOW_LOST | u32::MAX => {
                Err(Error::PeerDown(crate::PeerDown::LinkDown))
            }
            _ => Err(Error::PeerDown(crate::PeerDown::Restarted)),
        }
    }
}

struct ListenerGuard<'a>(&'a Cell<bool>);

impl Drop for ListenerGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn ticket_epoch(
    link: &Mapping,
    expected: BootEpoch,
) -> std::result::Result<BootEpoch, SessionError> {
    // The runtime invalidates status::EPOCH before resetting the mailbox.
    if check_status_epoch(link, expected).is_err()
        || matches!(
            link.read(proto::link::SHM_STATUS),
            proto::link::SHM_WINDOW_LOST | u32::MAX
        )
    {
        return Err(SessionError::Restarted);
    }
    BootEpoch::new(link.read(mailbox::BOOT_EPOCH))
}

/// Classify a failed session check or readback of a wake ticket: the startup and
/// terminal mailbox tickets, and the data and credit publishers. The ticket can only report
/// that it could no longer validate its session (`ticket_epoch` returns `Restarted`, and so
/// does a verified arm or seq readback of all ones). A following `SHM_STATUS` read decides.
/// All ones or `SHM_WINDOW_LOST` is `LinkDown`, anything else keeps `Restarted`. The result
/// therefore does not depend on which word read first (protocol.md §4.2).
pub(crate) fn classify_wake_session_error(link: &Mapping, error: SessionError) -> Error {
    if matches!(
        link.read(proto::link::SHM_STATUS),
        proto::link::SHM_WINDOW_LOST | u32::MAX
    ) {
        return Error::PeerDown(PeerDown::LinkDown);
    }
    error.into()
}

fn check_epoch(link: &Mapping, epoch: BootEpoch) -> Result<()> {
    check_epoch_word(link.read(mailbox::BOOT_EPOCH), epoch)
}

fn check_epoch_word(word: u32, epoch: BootEpoch) -> Result<()> {
    match word {
        u32::MAX => Err(Error::PeerDown(crate::PeerDown::LinkDown)),
        word if word != epoch.word() => Err(Error::PeerDown(crate::PeerDown::Restarted)),
        _ => Ok(()),
    }
}

fn check_status_epoch(link: &Mapping, epoch: BootEpoch) -> Result<()> {
    use proto::status::{ABI, ABI_VALUE, EPOCH};
    match (link.read(ABI), link.read(EPOCH)) {
        (u32::MAX, _) | (_, u32::MAX) => Err(Error::PeerDown(crate::PeerDown::LinkDown)),
        (ABI_VALUE, word) if word == epoch.word() => Ok(()),
        _ => Err(Error::PeerDown(crate::PeerDown::Restarted)),
    }
}

pub(crate) fn retire_rpc_wait(session: &Session, ctrl: usize) -> Result<()> {
    let offset = ctrl + proto::shm::wake::RX_WAIT;
    let link = &session.link;
    let arm = link.read(offset);
    if arm == u32::MAX {
        return Err(Error::PeerDown(crate::PeerDown::LinkDown));
    }
    if arm & 1 != 0 {
        // The reply mapping is exclusive. Retire an exited client's arm
        // before the request writer forces any inherited work.
        session.check()?;
        session.check_link_generation()?;
        link.write(offset, arm + 1);
        let _ = link.read(offset);
        barrier();
    }
    Ok(())
}

pub(crate) fn ring_waiter(
    session: &Session,
    words: Words<wake::Session>,
) -> Result<Ticket<wake::Session>> {
    let (scope, live) = ring_scope(session)?;
    Ok(unsafe { words.waiter(scope, live) }?)
}

fn ring_scope(session: &Session) -> Result<(wake::Session, Live<wake::Session>)> {
    let header = session.header;
    Ok((header.session()?, Box::new(move || header.session())))
}

pub(crate) type Publisher = proto::shm::wake::Publisher<wake::Session, Live<wake::Session>>;

pub(crate) fn ring_publisher(session: &Session, words: Words<wake::Session>) -> Result<Publisher> {
    let (scope, live) = ring_scope(session)?;
    Ok(unsafe { words.publisher(scope, live) }?)
}

pub(crate) struct RingPublisher {
    publisher: Publisher,
    commit: usize,
}

impl RingPublisher {
    pub(crate) fn new(
        session: &Session,
        words: Words<wake::Session>,
        commit: usize,
    ) -> Result<Self> {
        let publisher = ring_publisher(session, words)?;
        Ok(Self { publisher, commit })
    }

    pub(crate) fn publish(&mut self, link: &Mapping) -> Result<bool> {
        self.publisher
            .publish(|| {
                let _ = link.read(self.commit);
            })
            .map_err(|e| classify_wake_session_error(link, e))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn publish_without_head_readback(&mut self) -> Result<bool> {
        Ok(self.publisher.publish(|| {})?)
    }

    pub(crate) fn recover(&self) -> Result<bool> {
        Ok(self.publisher.needs_recovery_kick()?)
    }
}

#[cfg(test)]
pub(crate) mod startup_tests;
