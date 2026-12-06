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
    /// An overwrite ring dropped this many messages; the next read continues after them.
    Lost(u32),
    /// The deadline passed without observable progress. The peer may be silent or hung.
    Timeout,
    /// An explicit wait saw data at its deadline without a count. The wake may
    /// arrive late. The data is still available.
    NotifyLost,
    /// The requested duration cannot be represented as a monotonic deadline.
    InvalidDeadline,
    /// The firmware or endpoint does not support this wait or capability.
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
    /// The note declares this endpoint with another message type, direction or kind (a ring
    /// opened as a block, a channel whose two rings do not pair). Open it as declared.
    WrongEndpoint,
    /// The block is written by RP1 only (`writer = "rp1"`), or by both sides and so needs
    /// [`Block::begin_write`](crate::Block::begin_write).
    NotWritable,
    /// The shared-memory generation counter cannot advance any more in this boot. Reboot.
    GenerationsExhausted,
    /// RP1 answered startup outside the protocol: an unknown `SHM_STATUS`, a result for
    /// another request or with other capabilities, or a header that is not published although
    /// the window is ready. Build the firmware and rp1-linux from the same tree.
    Protocol,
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
            HeaderError::Misaligned => Self::setup("rp1:header is mapped misaligned"),
            HeaderError::NotPublished => Self::Protocol,
            HeaderError::OtherFirmware => Self::setup(
                "the shared-memory header was published for another note: \
                 the running firmware is not the one the boot DT describes",
            ),
            HeaderError::OtherSession => Self::PeerDown(PeerDown::Restarted),
        }
    }
}

impl From<SessionError> for Error {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Restarted | SessionError::NotReady => Self::PeerDown(PeerDown::Restarted),
            SessionError::Unsupported => Self::Unsupported,
            SessionError::Exhausted => Self::GenerationsExhausted,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Shm(e) => write!(f, "shared memory: {e}"),
            Self::Note(e) => write!(f, "boot DT note: {e}"),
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
            Self::WrongEndpoint => write!(
                f,
                "the note declares this endpoint with another type, direction or kind"
            ),
            Self::NotWritable => write!(f, "this side may not write the block that way"),
            Self::GenerationsExhausted => {
                write!(
                    f,
                    "the shared-memory generation cannot advance in this boot"
                )
            }
            Self::Protocol => write!(f, "RP1 answered startup outside the protocol"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Shm(e) => Some(e),
            Self::Note(e) => Some(e),
            _ => None,
        }
    }
}
