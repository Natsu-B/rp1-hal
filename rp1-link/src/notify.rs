//! How the two sides tell each other that a ring has data. Each endpoint carries its notifier
//! as a type parameter, chosen by the declaration (`notify = "poll"` or `"irq"`). [`Poll`]
//! compiles to nothing. IRQ endpoints use link-wake tickets (protocol.md §3.3).
//!
//! | Direction | Notifier | Signal |
//! |---|---|---|
//! | RP1 -> Linux | [`HostIrq`] | one pulse of MSI-X vector `rp1_proto::irq::VECTOR` |
//! | Linux -> RP1 | [`WakeDoorbell`] | the `PROCn_INTF` force bit of a bank-0 pin |
//!
//! # RP1 -> Linux
//!
//! The interrupt leaves hwirq 58 (rp1-mailbox / SCMI) alone: it pulses the `MSIX_CFG.TEST` bit
//! of the MSI-X vector no Linux driver uses. Linux receives it on the `rp1:irq` UIO node.
//!
//! The core that declares `host_irq = true` owns the vector ([`VectorOwner`]). TEST is ORed
//! with the vector's own hardware source, TIMER alarm 3, which `host_irq` also owns. The owner
//! masks and un-forces alarm 3 and clears its raw flag, leaving TEST as the only thing that can
//! raise the vector (HW 2026-11-05: forcing `TIMER.INTF` bit 3 raises the vector once and then
//! swallows TEST pulses until released).
//!
//! # Linux -> RP1
//!
//! Linux sets the force bit through the SET alias of `PROCn_INTF` and the bit stays set until
//! the reader acknowledges it (a level, protocol.md §3). The reader's ISR acknowledges it and
//! wakes the thread that owns the endpoints. The thread drains every ring that shares the
//! doorbell and raises the doorbell itself when a drain ran out of budget
//! ([`Progress::More`]).
use crate::mmio::{self, read, write};
use rp1_proto::{
    Message,
    irq::VECTOR,
    shm::{
        self, Error, Progress,
        wake::{Live, Publisher, Waiter, Words},
    },
    wake::{BootEpoch, Session, SessionError, mailbox},
};

/// PCIE_APBS MSIX_CFG(VECTOR), with the set and clear aliases.
const MSIX_CFG: usize = 0x4010_8008 + 4 * VECTOR as usize;
const MSIX_CFG_SET: usize = MSIX_CFG + 0x800;
const MSIX_CFG_CLR: usize = MSIX_CFG + 0xc00;
const MSIX_CFG_TEST: u32 = 1 << 1;
const TIMER0_VECTOR: u32 = 26;

// rp1-regdb `timer.toml`: TIMER at 0x400a_c000, atomic clear alias at +0x3000;
// INTS = (INTR & INTE) | INTF; INTS bit N is alarm N's interrupt (device.toml: TIMER_N = 26 + N).
const TIMER_BASE: usize = 0x400a_c000;
const ATOMIC_CLR: usize = 0x3000;
/// `INTR`: raw alarm flags, write-one-to-clear (regdb: verified_write = "hardware").
const TIMER_INTR: usize = TIMER_BASE + 0x34;
/// `INTE`: alarm interrupt enable, plain RW (regdb: write unverified; cleared through the
/// atomic clear alias, as `timer::Alarm::disable_interrupt` does).
const TIMER_INTE: usize = TIMER_BASE + 0x38;
/// `INTF`: alarm interrupt force. regdb marks write semantics unverified; on HW (2026-11-05,
/// devmem) writing 0x8 forced bit 3 and writing 0 released it, i.e. plain RW. The atomic clear
/// alias clears bit 3 without touching the other alarms' bits under plain-RW semantics.
const TIMER_INTF: usize = TIMER_BASE + 0x3c;
pub(crate) const TIMER_INTS: usize = TIMER_BASE + 0x40;
pub(crate) const ALARM_BIT: u32 = 1 << (VECTOR - TIMER0_VECTOR);

/// The notifier traits' methods: only endpoints call them, and only generated code makes the
/// notifiers that endpoints carry.
pub(crate) mod sealed {
    use super::{Error, Message, Progress, shm};

    /// Every method takes one. Its field is private to this crate and nothing returns one, so
    /// outside code cannot call the methods, not even through a public `Notify` / `Wake` bound.
    pub struct Token(pub(crate) ());

    /// The outcome of a notification step. `Lost` (the session no longer validates) is zero,
    /// so a caller on an ISRAM send path tests it with one compare-and-branch.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    #[repr(u32)]
    pub enum Woke {
        Lost = 0,
        /// No local pulse was confirmed: none was due, or it failed and stays pending.
        Quiet = 1,
        /// A local pulse completed.
        Pulsed = 2,
    }

    impl Woke {
        /// Whether the reader was pulsed, or [`Error::LinkLost`].
        #[inline(always)]
        pub(crate) fn result(self) -> Result<bool, Error> {
            match self {
                Self::Lost => Err(Error::LinkLost),
                Self::Quiet => Ok(false),
                Self::Pulsed => Ok(true),
            }
        }
    }

    pub trait Notify {
        #[inline(always)]
        fn check(&self, _: Token) -> Result<(), Error> {
            crate::ring::window_ready()
        }

        /// Wake the reader of `ring` if it sleeps.
        fn wake<T: Message>(&mut self, _: Token, ring: &mut shm::RingTx<T>) -> Woke;

        /// [`Self::wake`] for a serving loop's reply: `false` if the session was lost, so the
        /// loop stops before it takes another request. Whether a wake was sent is not needed.
        #[inline(always)]
        fn wake_reply<T: Message>(&mut self, token: Token, ring: &mut shm::RingTx<T>) -> bool {
            self.wake(token, ring) != Woke::Lost
        }

        /// `sent`, after waking the reader of `ring`, unless the wake finds the session gone.
        /// One call for the send paths, so that each send site only returns its result.
        #[inline(always)]
        fn wake_after<T: Message>(
            &mut self,
            token: Token,
            ring: &mut shm::RingTx<T>,
            sent: Result<(), Error>,
        ) -> Result<(), Error> {
            if self.wake(token, ring) == Woke::Lost {
                return Err(Error::LinkLost);
            }
            sent
        }
        /// Reserve up to `max` slots. An IRQ writer arms credit before rechecking Full.
        #[inline(always)]
        fn reserve<T: Message>(
            &mut self,
            _: Token,
            ring: &mut shm::RingTx<T>,
            max: u32,
        ) -> Result<u32, Error> {
            Ok(ring.writable_up_to(max))
        }

        /// Pulse for an armed, flagged reply unless the reader has already consumed it. Nothing
        /// is pulsed when the session no longer validates ([`Woke::Lost`]).
        /// A reader that has not armed (`RX_WAIT` even) gets `Quiet` without a session check:
        /// that check would sit on the common path of every serving loop in ISRAM. A loss after
        /// the reply's push is then reported by the next call.
        fn wake_requested<T: Message>(&mut self, _: Token, _: &shm::RingTx<T>) -> Woke {
            Woke::Quiet
        }
    }

    pub trait Wake {
        #[inline(always)]
        fn check(&self, _: Token) -> Result<(), Error> {
            crate::ring::window_ready()
        }

        /// Make the ring just attached notifiable: the first message wakes this reader. A
        /// session lost by then fails the open with [`Error::LinkLost`].
        fn opened<T: Message>(&mut self, _: Token, ring: &mut shm::RingRx<T>) -> Result<(), Error>;
        fn publish_credit<T: Message>(
            &mut self,
            _: Token,
            _: &shm::RingRx<T>,
        ) -> Result<(), Error> {
            Ok(())
        }

        fn cancel_receive(&mut self, _: Token) -> Result<(), Error> {
            Ok(())
        }

        /// Arm IRQ requests and retry reserving if a request raced the arm.
        fn reserve_after_rearm<T: Message>(
            &mut self,
            _: Token,
            _: &mut shm::RingRx<T>,
            _: impl FnOnce() -> Result<u32, Error>,
        ) -> Result<u32, Error> {
            Ok(0)
        }

        fn try_drain<T: Message>(
            &mut self,
            _: Token,
            ring: &mut shm::RingRx<T>,
            max: u32,
            f: impl FnMut(T, Option<bool>) -> Result<(), Error>,
        ) -> Result<Progress, Error>;

        /// [`Self::try_drain`] for a ring that no `rpc` serves, whose handler ignores the
        /// request flag. Of the generated endpoints, only an RPC request ring is attached direct.
        #[inline(always)]
        fn try_drain_plain<T: Message>(
            &mut self,
            token: Token,
            ring: &mut shm::RingRx<T>,
            max: u32,
            f: impl FnMut(T, Option<bool>) -> Result<(), Error>,
        ) -> Result<Progress, Error> {
            self.try_drain(token, ring, max, f)
        }
    }
}

/// How an RP1 writer tells Linux that data arrived: [`Poll`] or [`HostIrq`].
pub trait Notify: sealed::Notify {}
/// How Linux wakes an RP1 reader: [`Poll`] or [`WakeDoorbell`].
pub trait Wake: sealed::Wake {}

/// No notification: the peer polls. Costs nothing, and a `Poll` reader never arms its ring.
#[derive(Clone, Copy, Debug)]
pub struct Poll;

impl Notify for Poll {}
impl sealed::Notify for Poll {
    #[inline(always)]
    fn wake<T: Message>(&mut self, _: sealed::Token, _: &mut shm::RingTx<T>) -> sealed::Woke {
        sealed::Woke::Quiet
    }
}
impl Wake for Poll {}
impl sealed::Wake for Poll {
    #[inline(always)]
    fn opened<T: Message>(
        &mut self,
        _: sealed::Token,
        _: &mut shm::RingRx<T>,
    ) -> Result<(), Error> {
        Ok(())
    }
    #[inline(always)]
    fn try_drain<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &mut shm::RingRx<T>,
        max: u32,
        mut f: impl FnMut(T, Option<bool>) -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        for _ in 0..max.max(1) {
            let Some(value) = ring.pop()? else {
                return Ok(Progress::Idle);
            };
            f(value, None)?;
        }
        Ok(Progress::More)
    }
}

#[doc = include_str!("notify/vector_owner.md")]
pub struct VectorOwner {
    terminal_epochs: [u32; 2],
    _local: core::marker::PhantomData<core::cell::Cell<()>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum VectorError {
    SourceHigh,
    TestStuck,
}

impl VectorOwner {
    #[doc(hidden)]
    /// # Safety
    /// Generated resources only: the single core that owns TIMER.ALARM3 and the MSI-X TEST bit.
    pub unsafe fn __new() -> Self {
        // Mask the timer source before clearing its force and raw flag.
        write(TIMER_INTE + ATOMIC_CLR, ALARM_BIT);
        write(TIMER_INTF + ATOMIC_CLR, ALARM_BIT);
        write(TIMER_INTR, ALARM_BIT);
        write(MSIX_CFG_CLR, MSIX_CFG_TEST);
        Self {
            terminal_epochs: [0; 2],
            _local: core::marker::PhantomData,
        }
    }

    /// Check the low baseline after takeover. Both reads complete at the respective banks.
    pub fn ready(&self) -> Result<(), VectorError> {
        Self::check_source()
    }

    fn check_source() -> Result<(), VectorError> {
        if read(TIMER_INTS) & ALARM_BIT != 0 {
            return Err(VectorError::SourceHigh);
        }
        if read(MSIX_CFG) & MSIX_CFG_TEST != 0 {
            return Err(VectorError::TestStuck);
        }
        Ok(())
    }

    /// Pulse after the notification commit's same-window readback. A successful pulse
    /// confirms the local source went high and low. The listener may still miss the edge.
    pub fn pulse(&mut self) -> Result<(), VectorError> {
        Self::pulse_owned()
    }

    // Generated ring publishers execute on this same core. The section
    // serializes all TEST pulses, including calls from a local interrupt.
    #[rp1_rt::isram]
    fn pulse_owned() -> Result<(), VectorError> {
        mmio::section(|| {
            Self::check_source()?;
            write(MSIX_CFG_SET, MSIX_CFG_TEST);
            let high = read(MSIX_CFG) & MSIX_CFG_TEST != 0;
            write(MSIX_CFG_CLR, MSIX_CFG_TEST);
            let low = read(MSIX_CFG) & MSIX_CFG_TEST == 0;
            if high && low {
                Ok(())
            } else {
                Err(VectorError::TestStuck)
            }
        })
    }

    /// Relay newly published core terminal states to Linux over the owned vector.
    /// Call from the owner after startup and on each event before sleeping. A failed
    /// pulse leaves the terminal eligible for the next call. Requires live PCIe.
    ///
    /// When nothing new was published, the call only reads the two status blocks and returns
    /// `Ok(false)`. That check is always inlined, so it runs where its caller runs: in ISRAM
    /// from an `#[isram]` service loop, with or without `cargo rp1 build`'s automatic plan. A
    /// service loop calls this on every iteration, and a relay fetched from shared SRAM made
    /// the link IRQ round trip slower. When a terminal is new, the cold `pulse_new_terminals`
    /// publishes the ticket and calls the ISRAM pulse routine.
    #[inline(always)]
    pub fn pulse_terminals(&mut self) -> Result<bool, VectorError> {
        // Inline: an out-of-line check would leave the caller's ISRAM.
        if self.observed_epochs(rp1_rt::status::terminal_inline) == self.terminal_epochs {
            return Ok(false);
        }
        self.pulse_new_terminals()
    }

    #[rp1_rt::cold]
    fn pulse_new_terminals(&mut self) -> Result<bool, VectorError> {
        let epochs = self.terminal_epochs;
        self.pulse_observed_terminals(|core| {
            let terminal = rp1_rt::status::terminal(core)?;
            if epochs[core as usize] != terminal.epoch {
                publish_terminal_ticket();
            }
            Some(terminal)
        })
    }

    fn pulse_observed_terminals(
        &mut self,
        read_terminal: impl Fn(u8) -> Option<rp1_rt::status::Terminal>,
    ) -> Result<bool, VectorError> {
        let epochs = self.observed_epochs(read_terminal);
        if epochs == self.terminal_epochs {
            return Ok(false);
        }
        self.pulse()?;
        self.terminal_epochs = epochs;
        Ok(true)
    }

    #[inline(always)]
    fn observed_epochs(
        &self,
        read_terminal: impl Fn(u8) -> Option<rp1_rt::status::Terminal>,
    ) -> [u32; 2] {
        let mut epochs = self.terminal_epochs;
        for (core, epoch) in epochs.iter_mut().enumerate() {
            if let Some(terminal) = read_terminal(core as u8) {
                *epoch = terminal.epoch;
            }
        }
        epochs
    }
}

/// Notify the vector owner after proc0 commits a startup result.
///
/// # Safety
/// Generated proc0 startup only; PIN and OWNER are the validated startup route.
#[doc(hidden)]
pub unsafe fn __kick_startup_owner<const PIN: u8, const OWNER: u8>() {
    if OWNER == 0 {
        deliver_startup();
    } else {
        type Kick<const P: u8> = Doorbell<P, 1>;
        write(Kick::<PIN>::INTF_SET, Kick::<PIN>::BIT);
        let _ = read(Kick::<PIN>::INTF);
        rp1_proto::barrier();
    }
}

/// Scan after taking ownership, even when reset cleared a kick that arrived first.
///
/// # Safety
/// Generated code on the proc1 vector owner, after taking over the vector.
#[doc(hidden)]
pub unsafe fn __startup_owner_enter() {
    deliver_startup();
}

/// # Safety
/// Generated proc1 vector-owner dispatcher only; this force belongs to startup.
#[doc(hidden)]
pub unsafe fn __startup_owner_irq<const PIN: u8>() {
    on_startup_kick::<PIN>(deliver_startup);
}

fn on_startup_kick<const PIN: u8>(deliver: impl FnOnce()) {
    let kick = unsafe { Doorbell::<PIN, 1>::new() };
    if kick.ack_pending() {
        deliver();
    }
}

#[rp1_rt::cold]
fn deliver_startup() {
    #[cfg(not(test))]
    deliver_startup_from(
        rp1_proto::LINK_START as *mut u8,
        rp1_hal::platform::__startup_window_live,
    );
    // Host tests: the link page of the running test, and a live window.
    #[cfg(test)]
    startup_tests::LINK_PAGE.with(|page| deliver_startup_from(page.get(), || true));
}

fn deliver_startup_from(link: *mut u8, window_live: impl Fn() -> bool) {
    // Entry and IRQ can both observe the commit. Serialize link-ticket publication
    // with local pulses while leaving PERSTn delivery available.
    mmio::section(|| {
        let word = |offset| unsafe { link.wrapping_add(offset).cast::<u32>().read_volatile() };
        let status = || word(rp1_proto::link::SHM_STATUS);
        if matches!(status(), 0 | rp1_proto::link::SHM_WINDOW_LOST) || !window_live() {
            return;
        }
        let live = || {
            let epoch = BootEpoch::new(word(mailbox::BOOT_EPOCH))?;
            if epoch.word() != word(rp1_proto::status::EPOCH) {
                return Err(rp1_proto::wake::SessionError::Restarted);
            }
            Ok(epoch)
        };
        if let Ok(epoch) = live()
            && let Ok(mut publisher) = unsafe { Words::link(link).publisher(epoch, live) }
            && publisher
                .publish(|| {
                    let _ = status();
                })
                .unwrap_or(false)
            && window_live()
        {
            let _ = VectorOwner::pulse_owned();
        }
    });
}

fn publish_terminal_ticket() {
    let link = rp1_proto::LINK_START as usize;
    let live = || BootEpoch::new(read(link + mailbox::BOOT_EPOCH));
    if let Ok(epoch) = live()
        && let Ok(mut publisher) = unsafe { Words::link(link as *mut u8).publisher(epoch, live) }
    {
        let _ = publisher.publish(|| {
            let _ = read(link + mailbox::BOOT_EPOCH);
        });
    }
}

/// The session check of the link's waiters and publishers. A direct call of
/// `generated::wake_session`, so that the automatic ISRAM plan places it with its callers; a
/// `fn` pointer would hide it from the call graph.
#[derive(Clone, Copy)]
pub(crate) struct LiveSession;

impl Live<Session> for LiveSession {
    #[inline(always)]
    fn live(&self) -> Result<Session, SessionError> {
        crate::generated::wake_session()
    }
}

/// The RX ticket publisher, called only by the generated vector owner's rings.
#[doc(hidden)]
pub struct HostIrq {
    publisher: Publisher<Session, LiveSession>,
    pub(crate) credit: Option<Waiter<Session, LiveSession>>,
    data: *mut u8,
    ctrl: *mut u8,
    pulse: Pulse,
}

impl HostIrq {
    pub(crate) unsafe fn attach(data: *mut u8, ctrl: *mut u8, credit: bool) -> Result<Self, Error> {
        let live = LiveSession;
        let scope = live.live().map_err(|_| Error::LinkLost)?;
        let publisher =
            unsafe { Words::rx(data, ctrl).publisher(scope, live) }.map_err(|_| Error::LinkLost)?;
        let credit = credit
            .then(|| unsafe { Words::credit(data, ctrl).waiter(scope, live) })
            .transpose()
            .map_err(|_| Error::LinkLost)?;
        Ok(Self {
            publisher,
            credit,
            data,
            ctrl,
            pulse: Pulse::default(),
        })
    }

    pub(crate) fn waiting_for_credit(&self) -> bool {
        self.credit.as_ref().is_some_and(Waiter::is_armed)
    }

    /// For a wait over services that found this writer not ready: a credit publication for
    /// space the scan did not see may have spent the armed credit ticket. Arm a fresh one then,
    /// so that the next credit rings again. Returns whether it re-armed.
    #[rp1_rt::cold]
    pub(crate) fn rearm_credit_if_spent(&mut self) -> Result<bool, Error> {
        rearm_armed_if_spent(&mut self.credit)
    }

    pub(crate) fn reply_wake_ready<T: Message>(
        &self,
        ring: &shm::RingTx<T>,
    ) -> Result<bool, Error> {
        Ok(self.publisher.needs_commit().map_err(|_| Error::LinkLost)?
            && Self::requested_head(self.ctrl, ring))
    }

    /// The reader asked for a wake at the current head and has not taken that reply yet. Only
    /// an RPC reply ring asks, and `Server::new` admits only a reject ring, which cannot fall a
    /// full lap behind: the low `tail` word decides.
    fn requested_head<T: Message>(ctrl: *const u8, ring: &shm::RingTx<T>) -> bool {
        Self::load_ctrl(ctrl, shm::wake::RPC_WAIT_HEAD) == ring.head() && !ring.tail_at_head()
    }

    fn load_ctrl(ctrl: *const u8, offset: usize) -> u32 {
        u32::from_le(unsafe { ctrl.wrapping_add(offset).cast::<u32>().read_volatile() })
    }

    pub(crate) fn retry(&mut self) -> bool {
        self.pulse.retry() == sealed::Woke::Pulsed
    }

    pub(crate) fn pulse_failures(&self) -> u32 {
        self.pulse.failures
    }
}

#[derive(Default)]
struct Pulse {
    pending: bool,
    failures: u32,
}

impl Pulse {
    /// Pulse if one is pending. `Woke` rather than `bool`, so that a wake can end in this call.
    #[rp1_rt::isram]
    fn retry(&mut self) -> sealed::Woke {
        if !self.pending {
            return sealed::Woke::Quiet;
        }
        if VectorOwner::pulse_owned().is_err() {
            self.failures = self.failures.saturating_add(1);
            return sealed::Woke::Quiet;
        }
        self.pending = false;
        sealed::Woke::Pulsed
    }
}

impl Notify for HostIrq {}
impl sealed::Notify for HostIrq {
    #[inline(always)]
    fn check(&self, _: sealed::Token) -> Result<(), Error> {
        self.publisher.check_live().map_err(|_| Error::LinkLost)
    }

    // Not inlined: each send site, `wake_reply` included, is then one call and a result test.
    #[inline(never)]
    fn wake<T: Message>(&mut self, _: sealed::Token, _: &mut shm::RingTx<T>) -> sealed::Woke {
        let Ok(fresh) = self.publisher.publish(|| {
            let _ = unsafe { self.data.cast::<u32>().read_volatile() };
        }) else {
            return sealed::Woke::Lost;
        };
        self.pulse.pending |= fresh;
        self.pulse.retry()
    }

    #[inline(always)]
    fn reserve<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &mut shm::RingTx<T>,
        max: u32,
    ) -> Result<u32, Error> {
        let free = ring.writable_up_to(max);
        let Some(ticket) = &mut self.credit else {
            return Ok(free);
        };
        if free == 0 || ticket.is_armed() {
            reserve_credit(ticket, free, || ring.writable_up_to(max))
        } else {
            Ok(free)
        }
    }

    #[inline(always)]
    fn wake_requested<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &shm::RingTx<T>,
    ) -> sealed::Woke {
        if Self::load_ctrl(self.ctrl, shm::wake::RX_WAIT) & 1 == 0 {
            return sealed::Woke::Quiet;
        }
        let Ok(fresh) = self.publisher.publish_if(
            || {
                let _ = unsafe { self.data.cast::<u32>().read_volatile() };
            },
            || Self::requested_head(self.ctrl, ring),
        ) else {
            return sealed::Woke::Lost;
        };
        self.pulse.pending |= fresh;
        self.pulse.retry()
    }
}

#[rp1_rt::isram]
fn reserve_credit(
    ticket: &mut Waiter<Session, LiveSession>,
    mut free: u32,
    reread: impl FnOnce() -> u32,
) -> Result<u32, Error> {
    let lost = |_| Error::LinkLost;
    if free == 0 {
        if !ticket.is_armed() || ticket.pending().map_err(lost)? {
            ticket.arm().map_err(lost)?;
            free = reread();
        }
        if free == 0 {
            return Ok(0);
        }
    }
    if ticket.is_armed() {
        ticket.acknowledge_and_cancel().map_err(lost)?;
    }
    rp1_proto::barrier();
    Ok(free)
}

/// The downlink reader pairs the force-level ISR with RX tickets.
#[doc(hidden)]
pub struct WakeDoorbell<const PIN: u8, const CORE: u8> {
    pub(crate) ticket: Option<Waiter<Session, LiveSession>>,
    credit: Option<Publisher<Session, LiveSession>>,
    credit_pulse: Pulse,
    scope: Session,
    #[cfg(feature = "test-hooks")]
    pub(crate) skip_arm_readback: bool,
    /// The tail a `CONTROL_J2` drain credited before its unflushed arm.
    #[cfg(feature = "test-hooks")]
    credited_tail: Option<u32>,
}

/// The step shared by [`HostIrq::rearm_credit_if_spent`] and
/// [`WakeDoorbell::rearm_receive_if_spent`]: an endpoint without that ticket, or whose ticket
/// is not armed, has nothing to re-arm.
#[inline(always)]
fn rearm_armed_if_spent(ticket: &mut Option<Waiter<Session, LiveSession>>) -> Result<bool, Error> {
    match ticket {
        Some(ticket) if ticket.is_armed() => ticket.rearm_if_spent().map_err(|_| Error::LinkLost),
        _ => Ok(false),
    }
}

impl<const PIN: u8, const CORE: u8> WakeDoorbell<PIN, CORE> {
    pub(crate) unsafe fn attach(
        data: *mut u8,
        ctrl: *mut u8,
        direct: bool,
        credit: bool,
    ) -> Result<Self, Error> {
        let live = LiveSession;
        let scope = live.live().map_err(|_| Error::LinkLost)?;
        let lost = |_| Error::LinkLost;
        let ticket = (!direct)
            .then(|| unsafe { Words::rx(data, ctrl).waiter(scope, live) })
            .transpose()
            .map_err(lost)?;
        let credit = credit
            .then(|| unsafe { Words::credit(data, ctrl).publisher(scope, live) })
            .transpose()
            .map_err(lost)?;
        Ok(Self {
            ticket,
            credit,
            credit_pulse: Pulse::default(),
            scope,
            #[cfg(feature = "test-hooks")]
            skip_arm_readback: false,
            #[cfg(feature = "test-hooks")]
            credited_tail: None,
        })
    }

    pub(crate) fn credit_pulse_failures(&self) -> u32 {
        self.credit_pulse.failures
    }

    /// For a wait over services that found this endpoint not ready: a publication whose data
    /// the scan did not see may have spent the armed receive ticket. Arm a fresh one then, as
    /// the single-ring wait does, so that the next publication rings again. Returns whether it
    /// re-armed.
    #[rp1_rt::cold]
    pub(crate) fn rearm_receive_if_spent(&mut self) -> Result<bool, Error> {
        rearm_armed_if_spent(&mut self.ticket)
    }

    pub(crate) fn retry_credit(&mut self) -> Result<bool, Error> {
        sealed::Wake::check(self, sealed::Token(()))?;
        Ok(self.credit_pulse.retry() == sealed::Woke::Pulsed)
    }
}

impl<const PIN: u8, const CORE: u8> Wake for WakeDoorbell<PIN, CORE> {}
impl<const PIN: u8, const CORE: u8> sealed::Wake for WakeDoorbell<PIN, CORE> {
    #[inline(always)]
    fn check(&self, _: sealed::Token) -> Result<(), Error> {
        match crate::generated::wake_session() {
            Ok(current) if current == self.scope => Ok(()),
            _ => Err(Error::LinkLost),
        }
    }

    fn opened<T: Message>(
        &mut self,
        _: sealed::Token,
        _: &mut shm::RingRx<T>,
    ) -> Result<(), Error> {
        // The first thread slice scans queued work, including a publication
        // that preceded open. The force ISR only wakes the thread.
        if let Some(ticket) = &mut self.ticket {
            ticket
                .arm_with_verified_readback()
                .map_err(|_| Error::LinkLost)?;
        }
        Ok(())
    }

    fn publish_credit<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &shm::RingRx<T>,
    ) -> Result<(), Error> {
        // A `CONTROL_J2` drain credited this tail already. Another readback here would
        // complete its unflushed arm.
        #[cfg(feature = "test-hooks")]
        if self.credited_tail.take() == Some(ring.tail()) {
            return Ok(());
        }
        if let Some(credit) = &mut self.credit {
            self.credit_pulse.pending |=
                ring.publish_credit(credit).map_err(|_| Error::LinkLost)?;
            self.credit_pulse.retry();
        }
        Ok(())
    }

    fn cancel_receive(&mut self, _: sealed::Token) -> Result<(), Error> {
        if let Some(ticket) = &mut self.ticket
            && ticket.is_armed()
        {
            ticket.cancel().map_err(|_| Error::LinkLost)?;
        }
        Ok(())
    }

    #[rp1_rt::cold]
    fn reserve_after_rearm<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &mut shm::RingRx<T>,
        reserve: impl FnOnce() -> Result<u32, Error>,
    ) -> Result<u32, Error> {
        let Some(ticket) = &mut self.ticket else {
            return Ok(0);
        };
        let lost = |_| Error::LinkLost;
        if !ticket.is_armed() || ticket.pending().map_err(lost)? {
            ticket.arm().map_err(lost)?;
        }
        if ring.available() != 0 {
            reserve()
        } else {
            Ok(0)
        }
    }

    fn try_drain<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &mut shm::RingRx<T>,
        max: u32,
        handle: impl FnMut(T, Option<bool>) -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        self.drain_armed::<_, _, false>(ring, max, handle)
    }

    // No generated endpoint drains a direct ring this way: its direct path stays out of ISRAM,
    // so that each plain handler does not carry an ISRAM copy of `drain_requests`.
    fn try_drain_plain<T: Message>(
        &mut self,
        _: sealed::Token,
        ring: &mut shm::RingRx<T>,
        max: u32,
        handle: impl FnMut(T, Option<bool>) -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        self.drain_armed::<_, _, true>(ring, max, handle)
    }
}

impl<const PIN: u8, const CORE: u8> WakeDoorbell<PIN, CORE> {
    /// The ticketed drain. A ring attached direct has no ticket (a retired ticket is still
    /// present): [`drain_requests`], or [`drain_plain_direct`] out of ISRAM for a `PLAIN` drain.
    #[inline(always)]
    fn drain_armed<
        T: Message,
        F: FnMut(T, Option<bool>) -> Result<(), Error>,
        const PLAIN: bool,
    >(
        &mut self,
        ring: &mut shm::RingRx<T>,
        max: u32,
        mut handle: F,
    ) -> Result<Progress, Error> {
        let Some(ticket) = &mut self.ticket else {
            return if PLAIN {
                drain_plain_direct(ring, max, handle)
            } else {
                drain_requests(ring, max, handle)
            };
        };
        let mut budget = max.max(1);
        #[cfg(feature = "test-hooks")]
        let mut credited = {
            self.credited_tail = None;
            ring.tail()
        };
        loop {
            let mode = if ring.available() != 0 {
                if let Err(error) = pop_within(ring, &mut budget, &mut handle) {
                    return Err(retire(ticket, error));
                }
                if budget == 0 {
                    DrainMode::Exhausted
                } else {
                    DrainMode::Observed
                }
            } else {
                DrainMode::Empty
            };
            match finish_drain_ticket(
                ticket,
                mode,
                #[cfg(feature = "test-hooks")]
                self.skip_arm_readback,
            ) {
                DrainTicket::Lost => return Err(Error::LinkLost),
                DrainTicket::More => return Ok(Progress::More),
                DrainTicket::Rescan => {
                    if ring.available() != 0 {
                        continue;
                    }
                    return Ok(Progress::Idle);
                }
                DrainTicket::Idle => {}
            }
            #[cfg(feature = "test-hooks")]
            if !ticket.is_armed() && self.skip_arm_readback {
                // `CONTROL_J2`: credit the handled messages first, with their readback, then
                // arm without one. Nothing after the arm in this call reads through the
                // control window, so the arm stays posted.
                let credit = if ring.tail() != credited {
                    self.credit.as_mut()
                } else {
                    None
                };
                let (signal, more) = ring
                    .__credit_then_arm_without_readback(credit, ticket)
                    .map_err(|_| Error::LinkLost)?;
                credited = ring.tail();
                self.credited_tail = Some(credited);
                self.credit_pulse.pending |= signal;
                self.credit_pulse.retry();
                if more {
                    continue;
                }
            }
            return Ok(Progress::Idle);
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
#[repr(u32)]
enum DrainMode {
    Empty = 0,
    Observed = 1,
    Exhausted = 2,
}

#[derive(Clone, Copy, Eq, PartialEq)]
#[repr(u32)]
enum DrainTicket {
    Lost = 0,
    Idle = 1,
    More = 2,
    Rescan = 3,
}

/// Shared ticket retire/re-arm tail for [`WakeDoorbell::drain_armed`].
#[inline(never)]
fn finish_drain_ticket(
    ticket: &mut Waiter<Session, LiveSession>,
    mode: DrainMode,
    #[cfg(feature = "test-hooks")] skip_arm: bool,
) -> DrainTicket {
    if mode != DrainMode::Empty {
        if ticket.is_armed() && ticket.acknowledge_and_cancel().is_err() {
            return DrainTicket::Lost;
        }
        if mode == DrainMode::Exhausted {
            return DrainTicket::More;
        }
    } else if ticket.is_armed() {
        match ticket.pending() {
            Ok(true) => {
                // A pulse with no observed work can still consume this ticket.
                // Re-arm and rescan so a subsequent publication can notify us.
                if ticket.cancel().is_err() {
                    return DrainTicket::Lost;
                }
            }
            Ok(false) => return DrainTicket::Idle,
            Err(_) => return DrainTicket::Lost,
        }
    }
    #[cfg(feature = "test-hooks")]
    if skip_arm {
        return DrainTicket::Idle;
    }
    if ticket.arm().is_err() {
        return DrainTicket::Lost;
    }
    DrainTicket::Rescan
}

/// Retire the ticket of a drain that failed with `error`, so no writer signals a reader that
/// returned an error. A dead session has no ticket left to retire. Out of line: the error path
/// stays out of the ISRAM drain loops.
#[rp1_rt::cold]
fn retire(ticket: &mut Waiter<Session, LiveSession>, error: Error) -> Error {
    let _ = ticket.cancel();
    error
}

/// Pop and handle messages until the ring is empty or `budget` reaches zero.
#[inline(always)]
fn pop_within<T: Message>(
    ring: &mut shm::RingRx<T>,
    budget: &mut u32,
    handle: &mut impl FnMut(T, Option<bool>) -> Result<(), Error>,
) -> Result<(), Error> {
    while *budget != 0 {
        let Some(value) = ring.pop()? else { break };
        handle(value, None)?;
        *budget -= 1;
    }
    Ok(())
}

#[rp1_rt::isram]
fn drain_requests<T: Message>(
    ring: &mut shm::RingRx<T>,
    max: u32,
    handle: impl FnMut(T, Option<bool>) -> Result<(), Error>,
) -> Result<Progress, Error> {
    drain_direct(ring, max, handle)
}

/// [`drain_requests`] for a plain drain of a ring attached direct, which no generated endpoint
/// makes: only an RPC request ring is attached direct, and its `Server` drains with
/// `drain_requests`. Out of ISRAM, so that each plain handler does not carry an ISRAM copy;
/// placed like `#[rp1_rt::cold]` code but without the `#[cold]` hint, which would make the
/// compiler lay the ISRAM drain loops out anew.
#[inline(never)]
#[cfg_attr(
    all(target_arch = "arm", target_os = "none"),
    unsafe(link_section = ".text.rp1_cold")
)]
fn drain_plain_direct<T: Message>(
    ring: &mut shm::RingRx<T>,
    max: u32,
    handle: impl FnMut(T, Option<bool>) -> Result<(), Error>,
) -> Result<Progress, Error> {
    drain_direct(ring, max, handle)
}

/// The drain of a ring attached direct, shared by [`drain_requests`] and
/// [`drain_plain_direct`]: each takes its own copy where it is placed.
#[inline(always)]
fn drain_direct<T: Message>(
    ring: &mut shm::RingRx<T>,
    max: u32,
    mut handle: impl FnMut(T, Option<bool>) -> Result<(), Error>,
) -> Result<Progress, Error> {
    // The host forces after each head commit. The ISR clears the level
    // and sets an event, including when it races this drain.
    for _ in 0..max.max(1) {
        let Some((value, notify)) = ring.pop_request()? else {
            return Ok(Progress::Idle);
        };
        handle(value, Some(notify))?;
    }
    Ok(Progress::More)
}

// Each core has its own DSRAM copy. Only its doorbell ISR updates it.
#[cfg(not(test))]
static DOORBELL_EVENTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
std::thread_local! {
    static DOORBELL_EVENTS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

pub(crate) fn doorbell_events() -> u32 {
    #[cfg(not(test))]
    return DOORBELL_EVENTS.load(core::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    DOORBELL_EVENTS.get()
}

fn record_doorbell_event() {
    let next = doorbell_events().wrapping_add(1);
    #[cfg(not(test))]
    DOORBELL_EVENTS.store(next, core::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    DOORBELL_EVENTS.set(next);
}

/// Linux's doorbell for core CORE: the `PROCn_INTF` force bit of bank-0 pin PIN, declared as
/// `[procN] doorbell = PIN`. The generated resources give it to the core as `doorbell` and copy
/// it into the core's `notify = "irq"` linux-to-rp1 endpoints. The pin's pad stays unused.
#[derive(Clone, Copy)]
pub struct Doorbell<const PIN: u8, const CORE: u8> {
    _private: core::marker::PhantomData<core::cell::Cell<()>>,
}

impl<const PIN: u8, const CORE: u8> Doorbell<PIN, CORE> {
    const BIT: u32 = {
        assert!(
            PIN < 28 && CORE < 2,
            "a doorbell is a bank-0 pin of proc0 or proc1"
        );
        1 << PIN
    };
    /// `PROCn_INTF` of IO_BANK0, with its atomic SET and CLR aliases.
    const INTF: usize = 0x400d_0108 + 0xc * CORE as usize;
    const INTF_SET: usize = Self::INTF + 0x2000;
    const INTF_CLR: usize = Self::INTF + 0x3000;

    /// # Safety
    /// Generated resources only: core CORE declares `doorbell = PIN`.
    pub const unsafe fn new() -> Self {
        let _ = Self::BIT;
        Self {
            _private: core::marker::PhantomData,
        }
    }
    /// Whether the force bit is set (the doorbell rang and was not acknowledged yet).
    pub fn is_pending(self) -> bool {
        read(Self::INTF) & Self::BIT != 0
    }
    /// Drop the force. Once, at the top of the IO_BANK0 handler, before draining any ring that
    /// shares this doorbell: an ack between two drains could drop a ring's notification.
    pub fn ack(self) {
        write(Self::INTF_CLR, Self::BIT);
    }
    /// Acknowledge a pending doorbell and wake threads waiting for the link on either core.
    ///
    /// Call first in a custom `IO_BANK0` handler on this core, then service the GPIO pins.
    /// A GPIO-only interrupt leaves the link event count unchanged and skips SEV.
    /// Taking that IRQ already wakes the local WFE, and no link work needs a remote wake.
    #[inline]
    pub fn ack_and_signal(self) {
        self.ack_pending();
    }

    fn ack_pending(self) -> bool {
        if !self.is_pending() {
            return false;
        }
        self.ack();
        let _ = read(Self::INTF);
        record_doorbell_event();
        // send_event completes the bank read before signaling.
        rp1_rt::send_event();
        true
    }

    /// Force this core's own doorbell bit: the handler runs again (after [`Progress::More`]).
    /// Raise it once after handing the endpoint to its handler ([`RingRx`](crate::RingRx)).
    pub fn raise(self) {
        write(Self::INTF_SET, Self::BIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_registers_match_the_pac() {
        use rp1_hal::pac::{TIMER, generated::timer::RegisterBlock};

        // A zeroed register block keeps the test's references in mapped host memory.
        let block = unsafe { core::mem::zeroed::<RegisterBlock>() };
        let base = &raw const block as usize;
        let addresses = [
            block.intr() as *const _ as usize,
            block.inte() as *const _ as usize,
            block.intf() as *const _ as usize,
        ];
        let offsets = addresses.map(|address| address - base);
        assert_eq!(TIMER::PTR as usize, TIMER_BASE);
        assert_eq!(
            offsets.map(|offset| TIMER_BASE + offset),
            [TIMER_INTR, TIMER_INTE, TIMER_INTF]
        );
    }

    /// The alarm taken over is the one whose interrupt is the host vector (rp1-regdb
    /// `device.toml`: TIMER_3 = 29).
    #[test]
    fn takes_over_the_vector_source() {
        assert_eq!(rp1_hal::pac::Interrupt::TIMER_0 as u32, TIMER0_VECTOR);
        assert_eq!(rp1_hal::pac::Interrupt::TIMER_3 as u32, VECTOR);
        assert_eq!(ALARM_BIT, 1 << 3);
    }

    #[test]
    fn owner_confirms_the_pulse_and_preserves_terminal_for_retry() {
        use crate::mmio::fake::{self, Access::*};
        use rp1_proto::status::CoreState;
        use rp1_rt::status::Terminal;
        fake::trace_reads();
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        fake::set(MSIX_CFG, MSIX_CFG_TEST);
        let mut owner = unsafe { VectorOwner::__new() };
        assert_eq!(
            fake::take(),
            [
                Write(TIMER_INTE + ATOMIC_CLR, ALARM_BIT),
                Write(TIMER_INTF + ATOMIC_CLR, ALARM_BIT),
                Write(TIMER_INTR, ALARM_BIT),
                Write(MSIX_CFG_CLR, MSIX_CFG_TEST),
            ]
        );

        // A terminal from proc0 can predate the proc1 owner's first scan. No DDR
        // accesses, even for a terminal with no ring or Ready yet.
        let terminal = |core| {
            (core == 0).then_some(Terminal {
                epoch: 2,
                state: CoreState::Fault,
                reason: 3,
            })
        };
        fake::set(TIMER_INTS, ALARM_BIT);
        assert_eq!(
            owner.pulse_observed_terminals(terminal),
            Err(VectorError::SourceHigh)
        );
        assert_eq!(fake::take(), [Enter, Read(TIMER_INTS), Leave]);
        fake::set(TIMER_INTS, 0);
        // TEST SET without the alias models a source that failed to rise.
        assert_eq!(
            owner.pulse_observed_terminals(terminal),
            Err(VectorError::TestStuck)
        );
        fake::take();
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        assert_eq!(owner.pulse_observed_terminals(terminal), Ok(true));
        assert_eq!(
            fake::take(),
            [
                Enter,
                Read(TIMER_INTS),
                Read(MSIX_CFG),
                Write(MSIX_CFG_SET, MSIX_CFG_TEST),
                Read(MSIX_CFG),
                Write(MSIX_CFG_CLR, MSIX_CFG_TEST),
                Read(MSIX_CFG),
                Leave,
            ]
        );
        assert_eq!(owner.pulse_observed_terminals(terminal), Ok(false));
        assert!(fake::take().is_empty());
    }

    #[test]
    fn reply_retries_a_locally_failed_pulse_with_the_same_ticket() {
        use crate::mmio::fake;
        use rp1_proto::{LINK_START, link};

        let window = LINK_START as usize;
        fake::set(window + link::SHM_STATUS, link::SHM_READY);
        fake::set(window + link::SHM_GENERATION, 2);
        fake::set(window + mailbox::BOOT_EPOCH, 2);
        fake::set(TIMER_INTS, ALARM_BIT);
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        let mut data = [0u32; 128];
        let mut ctrl = [0u32; 32];
        ctrl[shm::wake::RX_WAIT / 4] = 1;
        let mut ring = unsafe {
            shm::RingTx::attach(
                data.as_mut_ptr().cast(),
                512,
                ctrl.as_ptr().cast(),
                128,
                4,
                shm::Overflow::Reject,
            )
        }
        .unwrap();
        let mut irq =
            unsafe { HostIrq::attach(data.as_mut_ptr().cast(), ctrl.as_mut_ptr().cast(), false) }
                .unwrap();
        ring.push(&9u32).unwrap();
        assert_eq!(
            sealed::Notify::wake(&mut irq, sealed::Token(()), &mut ring),
            sealed::Woke::Quiet
        );
        assert_eq!(data[shm::wake::RX_SEQ / 4], 1);
        assert_eq!(irq.pulse_failures(), 1);
        fake::set(TIMER_INTS, 0);
        assert_eq!(
            sealed::Notify::wake(&mut irq, sealed::Token(()), &mut ring),
            sealed::Woke::Pulsed
        );
        assert!(!irq.retry());
        assert_eq!(irq.pulse_failures(), 1);
    }

    #[test]
    fn rpc_services_preexisting_requests_and_only_armed_flagged_replies_pulse() {
        use crate::{
            RingRx, RingTx, Server,
            mmio::fake::{self, Access},
        };
        use rp1_proto::{
            LINK_START, link,
            shm::wake::{RPC_WAIT_HEAD, RX_SEQ, RX_WAIT},
        };

        let window = LINK_START as usize;
        fake::set(window + link::SHM_STATUS, link::SHM_READY);
        fake::set(window + link::SHM_GENERATION, 2);
        fake::set(window + mailbox::BOOT_EPOCH, 2);
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        let (mut down, mut down_ctrl) = ([0u64; 64], [0u64; 16]);
        let (mut up, mut up_ctrl) = ([0u64; 64], [0u64; 16]);
        let (down, down_ctrl, up, up_ctrl): (*mut u8, *mut u8, *mut u8, *mut u8) = (
            down.as_mut_ptr().cast(),
            down_ctrl.as_mut_ptr().cast(),
            up.as_mut_ptr().cast(),
            up_ctrl.as_mut_ptr().cast(),
        );
        let ov = shm::Overflow::Reject;
        let mut requests =
            unsafe { shm::RingTx::attach(down, 512, down_ctrl, 128, 4, ov) }.unwrap();
        let mut replies = unsafe { shm::RingRx::attach(up, 512, up_ctrl, 128, 4, ov) }.unwrap();
        requests.push_request(&17u32, true).unwrap();
        let doorbell =
            unsafe { WakeDoorbell::<27, 1>::attach(down, down_ctrl, true, false) }.unwrap();
        let rx = RingRx::open(
            unsafe { shm::RingRx::<u32>::attach(down, 512, down_ctrl, 128, 4, ov) }.unwrap(),
            doorbell,
        )
        .unwrap();
        assert!(!fake::take().contains(&Access::Write(0x400d_2114, 1 << 27)));
        let tx = RingTx::new(
            unsafe { shm::RingTx::<u32>::attach(up, 512, up_ctrl, 128, 4, ov) }.unwrap(),
            unsafe { HostIrq::attach(up, up_ctrl, false) }.unwrap(),
        );
        let mut server = Server::new(tx, rx);
        let pulses = || {
            fake::take()
                .into_iter()
                .filter(|access| *access == Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST))
                .count()
        };
        let arm = |head, ticket| unsafe {
            up_ctrl
                .add(RPC_WAIT_HEAD)
                .cast::<u32>()
                .write_volatile(head);
            up_ctrl.add(RX_WAIT).cast::<u32>().write_volatile(ticket);
        };

        assert_eq!(server.serve(0, |n| n), Ok(Progress::More));
        assert_eq!(pulses(), 0, "an unarmed ready-first reply must never pulse");
        arm(2, 1);
        assert_eq!(server.serve(4, |_| unreachable!()), Ok(Progress::Idle));
        assert_eq!(pulses(), 0, "the ticket is for a later reply");
        arm(1, 3);
        assert_eq!(server.serve(4, |_| unreachable!()), Ok(Progress::Idle));
        assert_eq!(
            pulses(),
            1,
            "the second force can arrive after an early reply"
        );
        assert_eq!(unsafe { up.add(RX_SEQ).cast::<u32>().read_volatile() }, 3);
        assert_eq!(server.serve(4, |_| unreachable!()), Ok(Progress::Idle));
        assert_eq!(pulses(), 0, "one pulse per ticket");
        assert_eq!(replies.pop(), Ok(Some(17)));

        requests.push_request(&23u32, false).unwrap();
        arm(2, 5);
        assert_eq!(server.serve(4, |n| n), Ok(Progress::Idle));
        assert_eq!(pulses(), 0, "an unflagged request cannot send an IRQ");
        assert_eq!(replies.pop(), Ok(Some(23)));
    }

    /// A plain drain of a ring attached direct, which no generated endpoint makes: the
    /// out-of-ISRAM copy (`drain_plain_direct`) drains like `drain_requests`, budget and order
    /// included.
    #[test]
    fn a_plain_drain_of_a_direct_ring_drains_like_a_request_drain() {
        use crate::{RingRx, mmio::fake};
        use rp1_proto::{LINK_START, link};

        let window = LINK_START as usize;
        fake::set(window + link::SHM_STATUS, link::SHM_READY);
        fake::set(window + link::SHM_GENERATION, 2);
        fake::set(window + mailbox::BOOT_EPOCH, 2);
        let (mut data, mut ctrl) = ([0u64; 64], [0u64; 16]);
        let (data, ctrl): (*mut u8, *mut u8) = (data.as_mut_ptr().cast(), ctrl.as_mut_ptr().cast());
        let ov = shm::Overflow::Reject;
        let mut requests = unsafe { shm::RingTx::attach(data, 512, ctrl, 128, 4, ov) }.unwrap();
        requests.push_request(&17u32, true).unwrap();
        requests.push_request(&23u32, false).unwrap();
        let doorbell = unsafe { WakeDoorbell::<27, 1>::attach(data, ctrl, true, false) }.unwrap();
        let mut rx = RingRx::open(
            unsafe { shm::RingRx::<u32>::attach(data, 512, ctrl, 128, 4, ov) }.unwrap(),
            doorbell,
        )
        .unwrap();
        let mut seen = std::vec::Vec::new();
        assert_eq!(rx.drain(1, |n| seen.push(n)), Ok(Progress::More));
        assert_eq!(rx.drain(4, |n| seen.push(n)), Ok(Progress::Idle));
        assert_eq!(seen, [17, 23]);
        assert_eq!(requests.free(), 4);
    }

    /// A direct RPC reply whose requested wake finds the session lost: `serve` returns
    /// `LinkLost` instead of `Idle`, and a pulse that failed earlier is not retried.
    #[test]
    fn a_requested_reply_wake_on_a_lost_session_is_link_lost() {
        use crate::{
            RingRx, RingTx, Server,
            mmio::fake::{self, Access},
        };
        use rp1_proto::{
            LINK_START, link,
            shm::wake::{RPC_WAIT_HEAD, RX_SEQ, RX_WAIT},
        };

        let window = LINK_START as usize;
        let status = window + link::SHM_STATUS;
        fake::set(status, link::SHM_READY);
        fake::set(window + link::SHM_GENERATION, 2);
        fake::set(window + mailbox::BOOT_EPOCH, 2);
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        let (mut down, mut down_ctrl) = ([0u64; 64], [0u64; 16]);
        let (mut up, mut up_ctrl) = ([0u64; 64], [0u64; 16]);
        let (down, down_ctrl, up, up_ctrl): (*mut u8, *mut u8, *mut u8, *mut u8) = (
            down.as_mut_ptr().cast(),
            down_ctrl.as_mut_ptr().cast(),
            up.as_mut_ptr().cast(),
            up_ctrl.as_mut_ptr().cast(),
        );
        let ov = shm::Overflow::Reject;
        let mut requests =
            unsafe { shm::RingTx::attach(down, 512, down_ctrl, 128, 4, ov) }.unwrap();
        let mut replies = unsafe { shm::RingRx::attach(up, 512, up_ctrl, 128, 4, ov) }.unwrap();
        let doorbell =
            unsafe { WakeDoorbell::<27, 1>::attach(down, down_ctrl, true, false) }.unwrap();
        let rx = RingRx::open(
            unsafe { shm::RingRx::<u32>::attach(down, 512, down_ctrl, 128, 4, ov) }.unwrap(),
            doorbell,
        )
        .unwrap();
        let tx = RingTx::new(
            unsafe { shm::RingTx::<u32>::attach(up, 512, up_ctrl, 128, 4, ov) }.unwrap(),
            unsafe { HostIrq::attach(up, up_ctrl, false) }.unwrap(),
        );
        let mut server = Server::new(tx, rx);
        let arm = |head, ticket| unsafe {
            up_ctrl
                .add(RPC_WAIT_HEAD)
                .cast::<u32>()
                .write_volatile(head);
            up_ctrl.add(RX_WAIT).cast::<u32>().write_volatile(ticket);
        };
        let pulses = || {
            fake::take()
                .into_iter()
                .filter(|access| *access == Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST))
                .count()
        };

        // The first reply's pulse fails locally and stays pending.
        requests.push_request(&17u32, true).unwrap();
        arm(1, 1);
        fake::set(TIMER_INTS, ALARM_BIT);
        assert_eq!(server.serve(2, |n| n), Ok(Progress::Idle));
        fake::set(TIMER_INTS, 0);
        assert_eq!(pulses(), 0);
        assert_eq!(server.pulse_failures(), 1);
        assert_eq!(replies.pop(), Ok(Some(17)));

        // The session is lost after the second reply's push, before its wake validates.
        requests.push_request(&23u32, true).unwrap();
        arm(2, 3);
        let served = server.serve(2, |n| {
            fake::set_after_reads(status, 1, link::SHM_WINDOW_LOST);
            n
        });
        assert_eq!(served, Err(Error::LinkLost));
        assert_eq!(
            pulses(),
            0,
            "the failed validation retried the pending pulse"
        );
        assert_eq!(unsafe { up.add(RX_SEQ).cast::<u32>().read_volatile() }, 1);
        fake::set(status, link::SHM_READY);
        assert_eq!(replies.pop(), Ok(Some(23)));
    }

    #[test]
    fn empty_doorbell_with_a_consumed_ticket_rearms_without_ack() {
        use crate::mmio::fake;
        use rp1_proto::{LINK_START, link};

        let window = LINK_START as usize;
        fake::set(window + link::SHM_STATUS, link::SHM_READY);
        fake::set(window + link::SHM_GENERATION, 2);
        fake::set(window + mailbox::BOOT_EPOCH, 2);
        let mut data = [0u64; 64];
        let mut ctrl = [0u64; 16];
        let mut ring = unsafe {
            shm::RingRx::<u32>::attach(
                data.as_ptr().cast(),
                512,
                ctrl.as_mut_ptr().cast(),
                128,
                4,
                shm::Overflow::Reject,
            )
        }
        .unwrap();
        let mut bell = unsafe {
            WakeDoorbell::<27, 1>::attach(
                data.as_mut_ptr().cast(),
                ctrl.as_mut_ptr().cast(),
                false,
                false,
            )
        }
        .unwrap();
        sealed::Wake::opened(&mut bell, sealed::Token(()), &mut ring).unwrap();
        unsafe {
            data.as_mut_ptr()
                .cast::<u32>()
                .add(shm::wake::RX_SEQ / 4)
                .write_volatile(1);
        }
        assert_eq!(
            sealed::Wake::try_drain(&mut bell, sealed::Token(()), &mut ring, 4, |_, _| panic!(
                "empty receiver"
            ),),
            Ok(Progress::Idle)
        );
        assert_eq!(ctrl[shm::wake::RX_WAIT / 8], 3);
    }

    #[test]
    fn doorbell_reads_its_bank_after_clear() {
        use crate::mmio::fake::{self, Access::*};
        type Bell = Doorbell<27, 1>;
        fake::trace_reads();
        fake::alias(Bell::INTF_CLR, Bell::INTF, false);
        fake::set(Bell::INTF, Bell::BIT);
        let bell = unsafe { Bell::new() };
        bell.ack_and_signal();
        assert_eq!(
            fake::take(),
            [
                Read(Bell::INTF),
                Write(Bell::INTF_CLR, Bell::BIT),
                Read(Bell::INTF)
            ]
        );
        assert!(!bell.is_pending());
    }

    #[test]
    fn custom_doorbell_dispatch_counts_only_a_pending_force() {
        type Bell = Doorbell<27, 1>;
        use crate::mmio::fake;
        fake::alias(Bell::INTF_CLR, Bell::INTF, false);
        let bell = unsafe { Bell::new() };
        let before = doorbell_events();
        fake::set(Bell::INTF, 1 << 22);
        bell.ack_and_signal();
        assert_eq!(doorbell_events(), before);
        fake::set(Bell::INTF, Bell::BIT | (1 << 22));
        bell.ack_and_signal();
        assert_eq!(doorbell_events(), before + 1);
        assert_eq!(fake::read(Bell::INTF), 1 << 22);
    }

    #[test]
    fn doorbell_registers_match_the_pac() {
        use crate::mmio::fake::{self, Access};
        use rp1_hal::pac::{IO_BANK0, generated::io_bank0::RegisterBlock};

        let block = unsafe { core::mem::zeroed::<RegisterBlock>() };
        let base = &raw const block as usize;
        let intf = [
            block.proc0_intf() as *const _ as usize - base,
            block.proc1_intf() as *const _ as usize - base,
        ]
        .map(|offset| IO_BANK0::PTR as usize + offset);
        assert_eq!(intf, [Doorbell::<26, 0>::INTF, Doorbell::<27, 1>::INTF]);

        let bell = unsafe { Doorbell::<26, 0>::new() };
        fake::take();
        bell.raise();
        bell.ack();
        assert_eq!(
            fake::take(),
            [
                Access::Write(0x400d_2108, 1 << 26),
                Access::Write(0x400d_3108, 1 << 26),
            ]
        );
        assert!(!bell.is_pending());
        fake::set(0x400d_0108, 1 << 26);
        assert!(bell.is_pending());
        // Another pin's force is not this doorbell.
        assert!(!unsafe { Doorbell::<27, 0>::new() }.is_pending());
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use crate::mmio::fake::{self, Access};
    use rp1_proto::{link, status};

    std::thread_local! {
        /// The link page `deliver_startup` scans in a host test.
        pub(super) static LINK_PAGE: core::cell::Cell<*mut u8> =
            const { core::cell::Cell::new(core::ptr::null_mut()) };
    }

    #[test]
    fn proc1_recovers_a_kick_that_arrived_before_its_vector_was_enabled() {
        type Kick = Doorbell<26, 1>;
        fake::alias(Kick::INTF_SET, Kick::INTF, true);
        fake::alias(Kick::INTF_CLR, Kick::INTF, false);
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        fake::trace_reads();

        let mut page = [0u32; mailbox::END / 4];
        page[status::EPOCH / 4] = 2;
        page[mailbox::BOOT_EPOCH / 4] = 2;
        page[mailbox::WAIT / 4] = 1;
        page[link::SHM_STATUS / 4] = link::SHM_READY;
        let base = page.as_mut_ptr().cast();

        unsafe { __kick_startup_owner::<26, 1>() };
        assert_eq!(
            fake::take(),
            [
                Access::Write(Kick::INTF_SET, 1 << 26),
                Access::Read(Kick::INTF),
            ]
        );
        // A pending-vector reset can drop the first kick: the force is gone. The owner's
        // entry scan still delivers the retained result once.
        fake::set(Kick::INTF, 0);
        fake::take();
        LINK_PAGE.with(|page| page.set(base));
        unsafe { __startup_owner_enter() };
        assert_eq!(page[mailbox::SEQ / 4], 1, "the owner entry did not scan");
        assert_eq!(
            fake::take()
                .iter()
                .filter(|op| **op == Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST))
                .count(),
            1
        );
        // A late kick for the same result finds it delivered and pulses nothing.
        fake::set(Kick::INTF, 1 << 26);
        on_startup_kick::<26>(|| deliver_startup_from(base, || true));
        let accesses = fake::take();
        assert_eq!(
            &accesses[..3],
            &[
                Access::Read(Kick::INTF),
                Access::Write(Kick::INTF_CLR, 1 << 26),
                Access::Read(Kick::INTF),
            ]
        );
        assert!(!accesses.contains(&Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST)));
        assert_eq!(fake::read(Kick::INTF), 0);

        // An old kick with an armed word cannot publish into an invalidated boot.
        page[status::EPOCH / 4] = 3;
        page[mailbox::WAIT / 4] = 3;
        deliver_startup_from(base, || true);
        assert_eq!(page[mailbox::SEQ / 4], 1);
        assert!(!fake::take().contains(&Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST)));
    }
}

#[cfg(test)]
mod credit_tests {
    use super::*;
    use crate::{Channel, RingRx, RingTx, mmio::fake};
    use rp1_proto::{LINK_START, link, shm::Overflow};

    #[repr(align(8))]
    struct RingMemory {
        data: [u32; 128],
        ctrl: [u32; 32],
    }

    impl RingMemory {
        fn wrapping() -> Self {
            let mut mem = Self {
                data: [0; 128],
                ctrl: [0; 32],
            };
            mem.data[shm::HEAD / 4] = u32::MAX - 1;
            mem.ctrl[shm::TAIL / 4] = u32::MAX - 1;
            mem
        }

        fn ends(&mut self) -> (shm::RingTx<u32>, shm::RingRx<u32>, Words<Session>) {
            let data = self.data.as_mut_ptr().cast();
            let ctrl = self.ctrl.as_mut_ptr().cast();
            let writer =
                unsafe { shm::RingTx::attach(data, 512, ctrl, 128, 16, Overflow::Reject) }.unwrap();
            let reader =
                unsafe { shm::RingRx::attach(data, 512, ctrl, 128, 16, Overflow::Reject) }.unwrap();
            (writer, reader, unsafe { Words::credit(data, ctrl) })
        }
    }

    #[test]
    fn writer_reservation_rechecks_after_publishing_its_arm() {
        let link_base = LINK_START as usize;
        fake::set(link_base + link::SHM_STATUS, link::SHM_READY);
        fake::set(link_base + link::SHM_GENERATION, 2);
        fake::set(link_base + mailbox::BOOT_EPOCH, 4);
        let live = LiveSession;
        let mut mem = RingMemory::wrapping();
        let (_, _, words) = mem.ends();
        let mut ticket = unsafe { words.waiter(live.live().unwrap(), live) }.unwrap();
        assert_eq!(
            reserve_credit(&mut ticket, 0, || {
                assert_eq!(mem.data[shm::wake::CREDIT_WAIT / 4] & 1, 1);
                1
            }),
            Ok(1)
        );
        assert_eq!(mem.data[shm::wake::CREDIT_WAIT / 4] & 1, 0);
    }

    #[test]
    fn full_channel_reserves_replies_and_releases_wrapping_request_batches() {
        use shm::wake::{CREDIT_ACK, CREDIT_SEQ, CREDIT_WAIT, RX_WAIT};
        let link_base = LINK_START as usize;
        fake::set(link_base + link::SHM_STATUS, link::SHM_READY);
        fake::set(link_base + link::SHM_GENERATION, 2);
        fake::set(link_base + mailbox::BOOT_EPOCH, 4);
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        let live = LiveSession;
        let scope = live.live().unwrap();

        let mut up = RingMemory::wrapping();
        let (mut reply_writer, mut replies, reply_words) = up.ends();
        assert_eq!(reply_writer.push_slice(&[0; 16]), 16);
        let mut peer_publish = unsafe { reply_words.publisher(scope, live) }.unwrap();

        let mut down = RingMemory::wrapping();
        let (mut requests, request_reader, request_words) = down.ends();
        let mut peer_wait = unsafe { request_words.waiter(scope, live) }.unwrap();
        let down_data = down.data.as_mut_ptr().cast();
        let down_ctrl = down.ctrl.as_mut_ptr().cast();
        let up_data = up.data.as_mut_ptr().cast();
        let up_ctrl = up.ctrl.as_mut_ptr().cast();
        let tx = RingTx::new(
            reply_writer,
            unsafe { HostIrq::attach(up_data, up_ctrl, true) }.unwrap(),
        );
        let rx = RingRx::open(
            request_reader,
            unsafe { WakeDoorbell::<27, 1>::attach(down_data, down_ctrl, false, true) }.unwrap(),
        )
        .unwrap();
        let mut channel = Channel { tx, rx };

        assert_eq!(
            requests.push_slice(&core::array::from_fn::<_, 16, _>(|i| i as u32 + 1)),
            16
        );
        peer_wait.arm().unwrap();
        assert_eq!(
            channel.respond(16, |_| unreachable!("reply ring is full")),
            Ok(Progress::Idle)
        );
        assert_eq!(down.ctrl[shm::TAIL / 4], u32::MAX - 1);
        assert_eq!(down.ctrl[RX_WAIT / 4] & 1, 0);
        assert_eq!(up.data[CREDIT_WAIT / 4] & 1, 1);

        assert_eq!(replies.pop().unwrap(), Some(0));
        assert!(replies.publish_credit(&mut peer_publish).unwrap());
        assert_eq!(up.ctrl[CREDIT_SEQ / 4], up.data[CREDIT_WAIT / 4]);
        fake::set(TIMER_INTS, ALARM_BIT);
        fake::take();
        assert_eq!(
            channel.respond(16, |n| {
                assert_eq!(n, 1);
                n
            }),
            Ok(Progress::More)
        );
        assert_eq!(down.ctrl[shm::TAIL / 4], u32::MAX);
        assert_eq!(up.data[CREDIT_ACK / 4], up.ctrl[CREDIT_SEQ / 4]);
        assert!(peer_wait.acknowledge().unwrap());
        assert_eq!(channel.credit_pulse_failures(), 1);
        assert!(!fake::take().contains(&fake::Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST)));
        fake::set(TIMER_INTS, 0);
        assert_eq!(channel.retry_credit(), Ok(true));
        assert_eq!(channel.retry_credit(), Ok(false));
        assert_eq!(channel.credit_pulse_failures(), 1);
        assert!(fake::take().contains(&fake::Access::Write(MSIX_CFG_SET, MSIX_CFG_TEST)));

        let mut batch = [0; 16];
        assert_eq!(replies.pop_into(&mut batch).unwrap(), 16);
        assert_eq!(&batch[..15], &[0; 15]);
        assert_eq!(batch[15], 1);
        assert_eq!(channel.respond(u32::MAX, |n| n), Ok(Progress::More));
        assert_eq!(down.ctrl[shm::TAIL / 4], 7);

        let mut other_down = RingMemory::wrapping();
        let (mut other_requests, mut other_rx, _) = other_down.ends();
        other_requests.push(&123).unwrap();
        assert_eq!(other_rx.pop().unwrap(), Some(123));
        assert_eq!(channel.respond(u32::MAX, |n| n), Ok(Progress::Idle));
        assert_eq!(replies.pop_into(&mut batch).unwrap(), 15);
        assert_eq!(
            &batch[..15],
            &core::array::from_fn::<_, 15, _>(|i| i as u32 + 2)
        );
        requests.push(&99).unwrap();
        let old = (up.data, up.ctrl, down.data, down.ctrl);
        fake::set(link_base + link::SHM_GENERATION, 4);
        assert_eq!(
            channel.respond(8, |_| unreachable!("stale session")),
            Err(Error::LinkLost)
        );
        assert_eq!(channel.send(&1), Err(Error::LinkLost));
        assert_eq!((up.data, up.ctrl, down.data, down.ctrl), old);
    }
}

mod relay;
pub use relay::TerminalRelay;
