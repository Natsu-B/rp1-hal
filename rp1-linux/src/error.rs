//! The one error type of rp1-linux.
use rp1_proto::note;
use rp1_proto::shm::{self, HeaderError};
use rp1_proto::status::{ABI_VERSION, CoreState};
use rp1_proto::wake::{SessionError, StartupError};
use std::{fmt, io};

/// Why an rp1-linux call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A system call failed, or a UIO node or the note in the boot DT is missing or does not
    /// match the firmware.
    Io(io::Error),
    /// A ring or block call failed; the variant names the remedy. Never `Lost`, which is
    /// [`Error::Lost`].
    Shm(shm::Error),
    /// The boot DT's note is malformed or of another version. Boot the firmware and its DT
    /// from the same build.
    Note(note::Error),
    /// The shared-memory header refused the session; the variant names the remedy. Never
    /// `OtherSession`, which is [`PeerDown::Restarted`].
    Header(HeaderError),
    /// The shared-memory header lists `header` regions, the boot DT's note `note` (the header
    /// matched the note's digest). The published header and the note disagree: compare the
    /// header's region count with the note's `SHM_REGION` records and the firmware's
    /// declaration.
    RegionCount { header: u32, note: u32 },
    /// An overwrite ring dropped this many messages; the next read continues after them.
    Lost(u32),
    /// The deadline passed without observable progress. The peer may be silent or hung.
    Timeout,
    /// An explicit wait saw data at its deadline without a count. The wake may
    /// arrive late. The data is still available.
    NotifyLost,
    /// The requested duration cannot be represented as a monotonic deadline.
    InvalidDeadline,
    /// The firmware or endpoint does not support this wait or capability. During startup:
    /// RP1 rejected the capability request (`0x11`); the note's LINK_WAKE has no startup
    /// doorbell or asks for capabilities Linux cannot use; the mailbox `OFFERED_CAPS` differs
    /// from the note's or lacks the required ones; a retained request in the mailbox has
    /// another opcode; or the request asks for a capability the firmware does not offer. An
    /// acceptance that does not fit the request is [`Protocol::InvalidAcceptance`] instead.
    Unsupported,
    /// A writable acquisition or Ready join cannot establish a safe handoff.
    TakeoverUnproven,
    /// The boot NOTE declares no shared memory.
    NoSharedMemory,
    /// RP1 rejected shared-memory startup for the current boot. During startup a committed
    /// rejection wins over a core's later terminal state (`PeerDown(Terminal)`); a changed
    /// boot epoch or a lost window still wins over the rejection.
    Startup(StartupError),
    /// Another owner holds the listener or endpoint, all RPC slots have outstanding requests, or a
    /// writer=both block has a write section open ([`crate::Block::begin_write`]).
    Busy,
    /// There is no endpoint to open under this name: the note declares no ring or block of
    /// this name; the name has a `-` (the rings `<name>-dn`/`<name>-up` are the halves of a
    /// channel or RPC and open only through it); or a channel or RPC is opened under a name
    /// the note declares as the other one (an RPC opened as a channel, a channel or unknown
    /// name opened as an RPC) or a channel neither of whose rings exists. A ring or block that
    /// exists with another kind, direction or message type is [`Error::WrongEndpoint`]. Open
    /// an endpoint the firmware declares.
    NoSuchEndpoint,
    /// RP1 cannot be used any more, with or without a session; the variant says why.
    PeerDown(PeerDown),
    /// The firmware's status words are layout version `firmware`, not this crate's.
    Abi { firmware: u16 },
    /// No session yet: call [`Firmware::wait_ready`](crate::Firmware::wait_ready) before
    /// opening endpoints.
    NoSession,
    /// The status snapshot is unstable or uninitialized. Both status reads and
    /// `wait_ready` also return this when the ABI word lacks the `RL` tag.
    NoStatus,
    /// A ring or block of this name exists, declared with another kind, direction or message
    /// type (a block opened as a ring, a ring to Linux opened as a ring to RP1, another element
    /// type; for a channel or RPC, a ring with another message type). Open it as declared. A
    /// channel opened as an RPC client, or an RPC as a channel, is [`Error::NoSuchEndpoint`].
    WrongEndpoint,
    /// The note declares the two rings of the channel or RPC `name` in a way that cannot form
    /// a pair; `reason` says how. The note contradicts itself: fix the declaration.
    InvalidPair { name: String, reason: PairFault },
    /// RP1 writes this block (`writer = "rp1"`); Linux may only read it.
    ReadOnly,
    /// Both sides write this block (`writer = "both"`): write it through
    /// [`Block::begin_write`](crate::Block::begin_write), which excludes the other writer.
    SharedBlock,
    /// RP1 answered startup outside the protocol; the variant carries what it published.
    /// Build the firmware and rp1-linux from the same tree.
    Protocol(Protocol),
}

/// How the two rings declared for a channel or RPC fail to pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PairFault {
    /// Only one of `<name>-dn` and `<name>-up` is declared, or an RPC record names a pair
    /// with neither.
    MissingRing,
    /// `<name>-dn` is not a ring to RP1, or `<name>-up` not a ring to Linux.
    Direction,
    /// The two rings are served by different RP1 cores.
    Cores,
    /// The RPC's two rings have different depths.
    RpcDepth,
    /// One of the RPC's rings overwrites; both have to reject.
    RpcOverwrite,
}

/// What RP1 published in answer to the startup request, when it is outside the protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Protocol {
    /// `SHM_STATUS` holds a value that is neither Ready nor a startup error for this request.
    Status { status: u32, seq: u32 },
    /// RP1 reported Ready with a result for request `seq`, not for `expected`.
    Sequence { seq: u32, expected: u32 },
    /// RP1 reported Ready but accepted `accepted`, which misses a capability of `expected` or
    /// has one RP1 does not offer. `expected` is derived from this profile (the mask Linux
    /// writes to `REQUIRED_CAPS`), not read back: a retained request may hold another one.
    InvalidAcceptance { accepted: u32, expected: u32 },
    /// RP1 reported Ready and `accepted` fits this profile, but differs from `required`, the
    /// `REQUIRED_CAPS` word read from the mailbox.
    AcceptanceMismatch { accepted: u32, required: u32 },
}

/// Why a peer is no longer usable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PeerDown {
    /// A core published a terminal status in the current boot. During startup, only when no
    /// rejection of the request was committed ([`Error::Startup`]).
    Terminal {
        /// RP1 core index.
        core: u8,
        /// The recorded terminal state.
        state: CoreState,
        /// The firmware stop, panic or fault reason.
        reason: u32,
    },
    /// The operation could no longer validate its session or wake ticket, and its diagnostic
    /// read did not establish [`PeerDown::LinkDown`]. An RP1 reboot is one cause: the boot
    /// epoch or the shared-memory generation changed. A failed session check or seq readback
    /// of a publisher (send or credit) is also `Restarted` unless the `SHM_STATUS` read that
    /// follows it shows a lost window (protocol.md §4.2).
    Restarted,
    /// RP1 is unreachable, as established by the operation's diagnostic read. Causes: that
    /// read through BAR2 returns `0xffff_ffff` (the PCIe link is down; `Firmware::open`,
    /// [`Monitor::status`](crate::Monitor::status), startup and a session); RP1 published that
    /// it lost the shared-memory window (`SHM_WINDOW_LOST`, seen by startup and a session); or,
    /// during startup, the published PCIe state `PLAT_PCIE` is
    /// [`PcieState::Lost`](rp1_proto::status::PcieState::Lost). `Monitor::status` itself
    /// returns this for an all-ones ABI or epoch word: it reports a published `SHM_WINDOW_LOST` as
    /// `Ok(Status { shm: ShmState::WindowLost, .. })`. Does not recover by retrying: reload
    /// RP1.
    LinkDown,
    /// An independent supervisor invalidated the current session.
    Supervisor,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The result has already identified that the session is gone: the link is down, RP1
    /// restarted, its live ABI is absent or incompatible, or a supervisor invalidated it.
    /// Such a wait ends without ticket writes (protocol.md §3.4): BAR2 may be inaccessible,
    /// or its words may belong to the next boot. A terminal core is excluded on purpose:
    /// its session can still be valid, so its cleanup still writes the tickets.
    pub(crate) fn invalidates_session(&self) -> bool {
        matches!(
            self,
            Self::PeerDown(PeerDown::LinkDown | PeerDown::Restarted | PeerDown::Supervisor)
                | Self::Abi { .. }
                | Self::TakeoverUnproven
                | Self::NoStatus
        )
    }

    /// [`Error::Io`] for a UIO node or note that is not what the firmware describes.
    pub(crate) fn setup(message: impl Into<String>) -> Self {
        Self::Io(io::Error::new(io::ErrorKind::InvalidData, message.into()))
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<shm::Error> for Error {
    fn from(e: shm::Error) -> Self {
        match e {
            shm::Error::Lost(n) => Self::Lost(n),
            e => Self::Shm(e),
        }
    }
}

impl From<note::Error> for Error {
    fn from(e: note::Error) -> Self {
        Self::Note(e)
    }
}

impl From<HeaderError> for Error {
    fn from(e: HeaderError) -> Self {
        match e {
            HeaderError::OtherSession => Self::PeerDown(PeerDown::Restarted),
            e => Self::Header(e),
        }
    }
}

impl From<SessionError> for Error {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Restarted | SessionError::NotReady => Self::PeerDown(PeerDown::Restarted),
            SessionError::Unsupported => Self::Unsupported,
            // Only RP1 advances the generation; its startup reports exhaustion as this.
            SessionError::Exhausted => Self::Startup(StartupError::Initialization),
            _ => Self::Unsupported,
        }
    }
}

impl fmt::Display for PairFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingRing => "one of its two rings is not declared",
            Self::Direction => "its rings do not run one each way",
            Self::Cores => "its rings are served by different cores",
            Self::RpcDepth => "its rings have different depths",
            Self::RpcOverwrite => "one of its rings overwrites",
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Shm(e) => write!(f, "shared memory: {e}"),
            Self::Note(e) => write!(f, "boot DT note: {e}"),
            Self::Header(e) => write!(f, "{e}"),
            Self::RegionCount { header, note } => write!(
                f,
                "the shared-memory header lists {header} regions, the boot DT's note {note}"
            ),
            Self::Lost(n) => write!(f, "{n} messages were overwritten"),
            Self::Timeout => write!(f, "timed out"),
            Self::NotifyLost => write!(f, "work was published without a wake before the deadline"),
            Self::InvalidDeadline => write!(f, "invalid monotonic deadline"),
            Self::Startup(reason) => write!(f, "RP1 startup failed ({reason:?})"),
            Self::Unsupported => write!(f, "unsupported link capability or wait mode"),
            Self::TakeoverUnproven => write!(f, "cannot establish a safe link takeover"),
            Self::NoSharedMemory => write!(f, "firmware declares no shared memory"),
            Self::Busy => write!(
                f,
                "the endpoint is held, all RPC slots are outstanding, or a shared block has a write section open"
            ),
            Self::NoSuchEndpoint => write!(f, "the firmware's note declares no such endpoint"),
            Self::PeerDown(PeerDown::Terminal {
                core,
                state,
                reason,
            }) => write!(f, "RP1 proc{core} is {state:?} (reason {reason:#x})"),
            Self::PeerDown(PeerDown::Restarted) => write!(f, "RP1 session restarted"),
            Self::PeerDown(PeerDown::LinkDown) => {
                write!(
                    f,
                    "RP1 is unreachable: PCIe link down or shared-memory window lost"
                )
            }
            Self::PeerDown(PeerDown::Supervisor) => {
                write!(f, "supervisor reported RP1 unavailable")
            }
            Self::Abi { firmware } => write!(
                f,
                "the firmware's status words are RL v{}, this rp1-linux reads \
                 v{}: build the firmware and rp1-linux from the same tree",
                rp1_proto::wire::Version(*firmware),
                rp1_proto::wire::Version(ABI_VERSION)
            ),
            Self::NoSession => write!(f, "no shared-memory session: call wait_ready first"),
            Self::NoStatus => write!(f, "the RP1 status words are not valid yet"),
            Self::WrongEndpoint => {
                write!(
                    f,
                    "the note declares this endpoint with another type or kind"
                )
            }
            Self::InvalidPair { name, reason } => {
                write!(f, "the note's rings for {name:?} do not pair: {reason}")
            }
            Self::ReadOnly => write!(f, "RP1 writes this block, Linux may only read it"),
            Self::SharedBlock => write!(f, "both sides write this block: use begin_write"),
            Self::Protocol(Protocol::Status { status, seq }) => write!(
                f,
                "RP1 answered startup with status {status:#x} for request {seq}"
            ),
            Self::Protocol(Protocol::Sequence { seq, expected }) => write!(
                f,
                "RP1 answered startup request {expected} with a result for request {seq}"
            ),
            Self::Protocol(Protocol::InvalidAcceptance { accepted, expected }) => write!(
                f,
                "RP1 accepted capabilities {accepted:#x}, which do not fit this profile's \
                 request {expected:#x}"
            ),
            Self::Protocol(Protocol::AcceptanceMismatch { accepted, required }) => write!(
                f,
                "RP1 accepted capabilities {accepted:#x}, the mailbox REQUIRED_CAPS holds \
                 {required:#x}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Shm(e) => Some(e),
            Self::Note(e) => Some(e),
            Self::Header(e) => Some(e),
            _ => None,
        }
    }
}
