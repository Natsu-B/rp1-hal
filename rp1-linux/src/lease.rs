//! The lease of the safety outputs: RP1 keeps them released only while Linux feeds it
//! (docs/protocol.md §10). Only for a firmware that declares `lease_ms`.
//!
//! Nothing here feeds by itself. Call [`Lease::feed`] from the code that computes the
//! set-points, so that the outputs end when that code stops, whatever stopped it: RP1 alone
//! decides when the lease expired.
//!
//! ```no_run
//! # fn control(last: u32) -> u32 { last }
//! # fn main() -> rp1_linux::Result<()> {
//! use std::{thread::sleep, time::Duration};
//! let firmware = rp1_linux::Firmware::open()?;
//! firmware.wait_ready(Duration::from_secs(10))?;
//! // Why the outputs ended last time. Taking the lease replaces the record.
//! println!("last trip: {:?}", firmware.trip()?);
//! let mut target = firmware.ring_tx::<[u32; 2]>("target")?;
//! let mut lease = firmware.lease()?;
//! let arm = lease.arm(Duration::from_secs(3))?;
//! let mut duty = 0;
//! loop {
//!     duty = control(duty);
//!     // The firmware drives a set-point only under the arm it names.
//!     target.send(&[arm.number(), duty])?;
//!     lease.feed()?; // `Lost`: decide whether to arm again.
//!     sleep(Duration::from_millis(10));
//! }
//! # }
//! ```
use crate::{
    Error, Firmware, Mapping, Monitor, PeerDown, Protocol, Result, Session, check_core, deadline,
    link_wake::owner,
    live::{Identity, Scope},
};
pub use rp1_proto::safety::lease::Reason;
use rp1_proto::{
    note::LeaseRecord,
    safety::lease::{self as proto, ArmError, Lost, SafeState, TripError, Unavailable, Word},
};
use std::{
    fmt,
    fs::File,
    rc::Rc,
    task::Poll,
    time::{Duration, Instant},
};

/// Why a [`Lease`] call failed although RP1 can be reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LeaseError {
    /// No arm is held: [`Lease::arm`] first.
    NotArmed,
    /// RP1 ended the arm and forced the outputs safe. [`Firmware::trip`] says why.
    Lost,
    /// RP1 ended the arm this call asked for before it was seen armed. The outputs may have
    /// been released for a moment. Arming again is a new decision.
    Refused,
    /// RP1 offered every arm number of this boot. The outputs stay safe until RP1 is reloaded.
    Exhausted,
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotArmed => "no arm is held",
            Self::Lost => "RP1 ended the arm and forced the outputs safe",
            Self::Refused => "RP1 ended the arm before it was seen armed",
            Self::Exhausted => "RP1 offers no more arms until it is reloaded",
        })
    }
}

/// The arm a [`Lease`] got. Send its number with every set-point computed under it: the
/// firmware refuses the others. It is a tag only and does not prove that the arm still holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arm(u32);
impl Arm {
    pub fn number(self) -> u32 {
        self.0
    }
}

/// RP1's record of the last time it forced the outputs safe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trip {
    /// The arm that ended.
    pub arm: u32,
    /// `None` for a reason this version does not know.
    pub reason: Option<Reason>,
    /// The reason as RP1 stored it.
    pub raw_reason: u8,
    /// RP1's TIMER, µs.
    pub at_us: u64,
}

/// The lease's words of the link page, in the note's protocol.
struct Page<'a>(&'a Mapping);
impl proto::Link for Page<'_> {
    fn load(&mut self, word: Word) -> u32 {
        self.0.read(word.offset())
    }
    fn store(&mut self, word: Word, value: u32) {
        self.0.write(word.offset(), value);
    }
}

/// `duration` in µs; one that does not fit is as good as endless.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// The monotonic clock in µs since the lease was taken.
struct Clock(Instant);
impl Clock {
    fn now(&self) -> u64 {
        #[cfg(test)]
        if let Some(now) = tests::clock::now() {
            return now;
        }
        micros(self.0.elapsed())
    }
    fn at(&self, end: Instant) -> u64 {
        micros(end.saturating_duration_since(self.0))
    }
    fn sleep(us: u64) {
        #[cfg(test)]
        if tests::clock::sleep(us) {
            return;
        }
        std::thread::sleep(Duration::from_micros(us));
    }
}

/// The right to arm the safety outputs, held by one client at a time. From
/// [`Firmware::lease`].
///
/// Dropping it cancels an arm. A client that dies without a drop loses the arm when the lease
/// expires.
pub struct Lease {
    inner: proto::Lease,
    record: LeaseRecord,
    clock: Clock,
    session: Rc<Session>,
    /// Lock byte 2 of `rp1:link`, released after the drop's cancel.
    _lock: File,
}

impl Lease {
    fn take(session: Rc<Session>, record: LeaseRecord) -> Result<Self> {
        let lock = owner::lock_fresh(&session.link, owner::LEASE)?;
        // The former holder may have lived in another session.
        check(&session)?;
        let clock = Clock(Instant::now());
        let mut page = Page(&session.link);
        let inner = proto::Lease::take(&mut page, record.store_gap_us(), clock.now());
        Ok(Self {
            inner: inner.map_err(unavailable)?,
            record,
            clock,
            session,
            _lock: lock,
        })
    }

    /// [`Lease::arm_until`] `timeout` from now. `Err(InvalidDeadline)` if that is no instant; an
    /// arm held is cancelled then too.
    pub fn arm(&mut self, timeout: Duration) -> Result<Arm> {
        let end = self.clock.now().saturating_add(micros(timeout));
        if let Err(error) = deadline(timeout) {
            // Whether or not the cancel could be stored, the arm is no longer held.
            let _ = self.disarm();
            return Err(error);
        }
        self.arm_by(end)
    }

    /// Ask RP1 for one arm and wait until its outputs are released or `end` has passed. An arm
    /// held is cancelled first.
    ///
    /// RP1 offers at most one arm per second, and none while a core is down or a progress
    /// source is late. After an error no arm is held; the outputs may have been released for a
    /// moment before it.
    pub fn arm_until(&mut self, end: Instant) -> Result<Arm> {
        self.arm_by(self.clock.at(end))
    }

    fn arm_by(&mut self, end: u64) -> Result<Arm> {
        self.check()?;
        let now = self.clock.now();
        let timeout = end.saturating_sub(now);
        let session = self.session.clone();
        let mut page = Page(&session.link);
        self.inner.begin_arm(&mut page, now, Some(timeout));
        loop {
            let now = self.clock.now();
            match self.inner.poll_arm(&mut page, now) {
                Poll::Ready(result) => return result.map(Arm).map_err(arm_error),
                Poll::Pending => {}
            }
            Clock::sleep(self.record.store_gap_us().min(end.saturating_sub(now)));
            self.check()?;
        }
    }

    /// Keep the arm. Call it more often than [`Lease::feed_budget`]; calls closer together
    /// than an eighth of the monitor's period only look whether the arm still holds.
    ///
    /// After an error no arm is held.
    pub fn feed(&mut self) -> Result<()> {
        if self.inner.armed().is_none() {
            return Err(Error::Lease(LeaseError::NotArmed));
        }
        self.check()?;
        let now = self.clock.now();
        self.inner
            .feed(&mut Page(&self.session.link), now)
            .map_err(lost)
    }

    /// Cancel the arm, if one is held. RP1 forces the outputs safe at its next monitor tick.
    /// After an error nothing was stored, and the arm ends when the lease expires.
    pub fn disarm(&mut self) -> Result<()> {
        if self.inner.armed().is_none() {
            return Ok(());
        }
        let session = self.session.clone();
        if let Err(error) = session.check() {
            self.inner.abandon();
            return Err(error);
        }
        self.inner.disarm(&mut Page(&session.link));
        Ok(())
    }

    /// The longest time from the start of one [`Lease::feed`] to the end of the next at which
    /// the arm cannot expire. It includes the time this thread is not running.
    pub fn feed_budget(&self) -> Duration {
        Duration::from_micros(self.record.feed_budget_us())
    }

    /// Nothing is stored into a session that is gone, nor asked of a core that ended.
    fn check(&mut self) -> Result<()> {
        check(&self.session).inspect_err(|_| self.inner.abandon())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.disarm();
    }
}

fn check(session: &Session) -> Result<()> {
    session.check()?;
    check_core(&session.link, 0)?;
    check_core(&session.link, 1)
}

fn unavailable(error: Unavailable) -> Error {
    match error {
        Unavailable::Down => Error::PeerDown(PeerDown::LinkDown),
        Unavailable::UnknownState(word) => Error::Protocol(Protocol::SafeState { word }),
    }
}

fn arm_error(error: ArmError) -> Error {
    Error::Lease(match error {
        ArmError::Timeout => return Error::Timeout,
        ArmError::Unavailable(error) => return unavailable(error),
        ArmError::Exhausted => LeaseError::Exhausted,
        ArmError::Refused => LeaseError::Refused,
        // `NotArming`, and any later reason: no arm is held.
        _ => LeaseError::NotArmed,
    })
}

fn lost(Lost(seen): Lost) -> Error {
    match seen.map(SafeState::decode) {
        Some(Err(error)) => unavailable(error),
        Some(Ok(_)) => Error::Lease(LeaseError::Lost),
        None => Error::Lease(LeaseError::NotArmed),
    }
}

/// Looks at a record that RP1 is replacing before [`Error::Busy`].
const TRIP_READS: usize = 4;

pub(crate) fn read_trip(link: &Mapping) -> Result<Option<Trip>> {
    for _ in 0..TRIP_READS {
        let id = Identity::begin(link, Scope::Status)?;
        let trip = proto::read_trip(&mut Page(link));
        id.finish(link, Scope::Status)?;
        match trip {
            Ok(trip) => {
                return Ok(trip.map(|trip| Trip {
                    arm: trip.arm,
                    reason: trip.reason,
                    raw_reason: trip.raw_reason,
                    at_us: trip.at,
                }));
            }
            Err(TripError::Unavailable(error)) => return Err(unavailable(error)),
            Err(TripError::Incomplete) => {}
        }
    }
    Err(Error::Busy)
}

impl Firmware {
    /// Take the lease of the safety outputs, after [`Firmware::wait_ready`].
    ///
    /// Read [`Firmware::trip`] first: this cancels the arm that is offered or held, which
    /// replaces the record. The first [`Lease::arm`] therefore takes up to about a second more.
    ///
    /// `Err(Busy)` while another client holds it, `Err(Unsupported)` if the firmware declares
    /// no `lease_ms`.
    pub fn lease(&self) -> Result<Lease> {
        let record = self.index.lease.ok_or(Error::Unsupported)?;
        Lease::take(self.session()?, record)
    }

    /// [`Monitor::trip`] through this firmware's link mapping.
    pub fn trip(&self) -> Result<Option<Trip>> {
        self.monitor.trip()
    }
}

impl Monitor {
    /// The last time RP1 forced the safety outputs safe; `None` if it has not since its boot.
    /// Needs neither a session nor the lease.
    ///
    /// `Err(Unsupported)` if the firmware declares no `lease_ms`, `Err(Busy)` if RP1 kept
    /// replacing the record, and [`Protocol::SafeState`] if its state is not known here.
    pub fn trip(&self) -> Result<Option<Trip>> {
        if !self.lease {
            return Err(Error::Unsupported);
        }
        read_trip(&self.link)
    }
}

#[cfg(test)]
mod tests;
