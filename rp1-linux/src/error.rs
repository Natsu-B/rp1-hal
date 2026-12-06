//! The one error type of rp1-linux.
use rp1_proto::note;
use rp1_proto::shm::{self, HeaderError};
use rp1_proto::status::{ABI_VERSION, CoreState};
use rp1_proto::wake::{SessionError, StartupError};
use std::{fmt, io};

/// Why an rp1-linux call failed.
#[derive(Debug)]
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
    /// The shared-memory header lists `header` regions, the boot DT's note `note`: the running
    /// firmware is not the one the boot DT describes. Boot them from the same build.
    RegionCount { header: u32, note: u32 },
    /// The note's LINK record declares no doorbell for this RP1 core (0 = proc0), but an
    /// endpoint it serves needs one. The note contradicts itself: rebuild the firmware.
    NoDoorbell { core: u8 },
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
    /// RP1 rejected the capability request, or the configuration asks for one the firmware
    /// does not offer.
    Unsupported,
    /// The boot NOTE declares no shared memory.
    NoSharedMemory,
    /// RP1 rejected shared-memory startup for the current boot. During startup a committed
    /// rejection wins over a core's later terminal state (`PeerDown(Terminal)`); a changed
    /// boot epoch or a lost window still wins over the rejection.
    Startup(StartupError),
    /// Another owner holds the listener or endpoint, all RPC slots have outstanding requests, or a
    /// writer=both block has a write section open ([`crate::Block::begin_write`]).
    Busy,
    /// The firmware's note has no such endpoint (or, for status, no LINK record).
    Unknown,
    /// The current session lost its serving core or its connection.
    PeerDown(PeerDown),
    /// BAR2 reads 0xffff_ffff: the PCIe link to RP1 is down. An attached
    /// session reports this through `PeerDown(LinkDown)`.
    LinkDown,
    /// The firmware's status words are layout version `firmware`, not this crate's.
    Abi { firmware: u16 },
    /// No session yet: call [`Firmware::wait_ready`](crate::Firmware::wait_ready) before
    /// opening endpoints.
    NoSession,
    /// The status words are not valid now: RP1 has not written them yet, or it restarted
    /// during the read. Read again.
    NoStatus,
    /// The note declares this endpoint with another message type or kind (a ring opened as a
    /// block, a channel opened as an RPC client, another element type). Open it as declared.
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
pub enum Protocol {
    /// `SHM_STATUS` holds a value that is neither Ready nor a startup error for this request.
    Status { status: u32, seq: u32 },
    /// RP1 reported Ready with a result for request `seq`, not for `expected`.
    Sequence { seq: u32, expected: u32 },
    /// RP1 reported Ready but accepted `accepted`, which is not the set `requested` that
    /// Linux wrote to `REQUIRED_CAPS`, or exceeds what RP1 offers.
    Acceptance { accepted: u32, requested: u32 },
}

/// Why a peer is no longer usable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    /// The boot epoch or shared-memory generation changed.
    Restarted,
    /// The current session lost its PCIe window.
    LinkDown,
    /// An independent supervisor invalidated the current session.
    Supervisor,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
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
            Self::NoDoorbell { core } => {
                write!(
                    f,
                    "the note's LINK record declares no doorbell for proc{core}"
                )
            }
            Self::Lost(n) => write!(f, "{n} messages were overwritten"),
            Self::Timeout => write!(f, "timed out"),
            Self::NotifyLost => write!(f, "work was published without a wake before the deadline"),
            Self::InvalidDeadline => write!(f, "invalid monotonic deadline"),
            Self::Startup(reason) => write!(f, "RP1 startup failed ({reason:?})"),
            Self::Unsupported => write!(f, "unsupported link capability or wait mode"),
            Self::NoSharedMemory => write!(f, "firmware declares no shared memory"),
            Self::Busy => write!(
                f,
                "the endpoint is held, all RPC slots are outstanding, or a shared block has a write section open"
            ),
            Self::Unknown => write!(f, "the firmware's note has no such endpoint"),
            Self::PeerDown(PeerDown::Terminal {
                core,
                state,
                reason,
            }) => write!(f, "RP1 proc{core} is {state:?} (reason {reason:#x})"),
            Self::PeerDown(PeerDown::Restarted) => write!(f, "RP1 session restarted"),
            Self::PeerDown(PeerDown::LinkDown) => write!(f, "RP1 session lost its PCIe link"),
            Self::PeerDown(PeerDown::Supervisor) => {
                write!(f, "supervisor reported RP1 unavailable")
            }
            Self::LinkDown => write!(f, "BAR2 reads 0xffffffff: PCIe link down"),
            Self::Abi { firmware } => write!(
                f,
                "the firmware's status words are RL v{firmware}, this rp1-linux reads \
                 v{ABI_VERSION}: build the firmware and rp1-linux from the same tree"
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
            Self::Protocol(Protocol::Acceptance {
                accepted,
                requested,
            }) => write!(
                f,
                "RP1 accepted capabilities {accepted:#x} for the requested {requested:#x}"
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
