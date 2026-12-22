//! Errors of the shared-memory endpoints: rings, blocks, the newest-value region and the header.
use core::fmt;

/// Why a ring, block or newest-value call failed. Each variant has one cause and one remedy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// A reject ring has no free slot. Nothing was written, and the writer counts the message
    /// in `dropped`. Send it again once the reader has consumed some, or drop it.
    Full,
    /// An overwrite ring overwrote this many messages before they were read. The reader has
    /// already moved past them: account for the gap and read again.
    Lost(u32),
    /// A block read overlapped a write section and returned no value. Read again.
    Retry,
    /// The shared memory holds a state that no writer of this element type produces: an index
    /// past the ring's depth, or a slot whose sequence or length word is wrong. The failing
    /// slot stays unread, so the same call fails again until the memory changes; a batch call
    /// may already have consumed the valid slots before it. Stop using the endpoint: the peer
    /// is broken, or it was built with another declaration.
    Corrupt,
    /// The shared-memory window or the endpoint's session is gone: PERSTn took the window, the
    /// session no longer validates (its boot epoch or generation changed), or a load through
    /// the window read all ones. The endpoint does not recover; RP1 has to be reloaded. On RP1
    /// the window state is checked before the access (best effort, see `rp1_link`).
    LinkLost,
    /// The call is not available in this ring's overflow mode (an RPC request or `newest` on
    /// an overwrite ring). A caller bug: use the calls of the ring's mode.
    WrongMode,
    /// The mapping handed to `attach` does not fit the endpoint: misaligned, shorter than the
    /// depth and element need, a depth that is not a power of two up to 2^30, or an element of
    /// zero or too many bytes. A caller bug: attach with the declared region's geometry.
    Layout,
    /// A word range ends past the block's value. A caller bug: stay within
    /// `Block::<T>::WORDS`.
    OutOfBounds,
    /// An earlier `serve` of this RPC server took a request and its reply failed: the reply was
    /// not published (request and reply indices no longer pair), or it was published and its wake
    /// found the session lost. That call returned the cause; every later `serve` returns this, as
    /// does a wait whose scan reaches the server (in `WaitError::Link`). A loss at the post-drain
    /// direct wake latches nothing (later calls return `LinkLost`). Reload RP1, reopen endpoints.
    ReplyFailed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("the ring is full"),
            Self::Lost(n) => write!(f, "{n} messages were overwritten before they were read"),
            Self::Retry => f.write_str("a write overlapped the block read"),
            Self::Corrupt => f.write_str("the shared memory holds a state no writer produces"),
            Self::LinkLost => f.write_str("the shared-memory window or session is gone"),
            Self::WrongMode => f.write_str("the call does not apply to this ring's overflow mode"),
            Self::Layout => f.write_str("the mapping does not fit the endpoint"),
            Self::OutOfBounds => f.write_str("the word range ends past the block's value"),
            Self::ReplyFailed => f.write_str("an earlier reply of this server failed"),
        }
    }
}

impl core::error::Error for Error {}

/// Why [`Header::open`](super::Header::open) refused the DDR region header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HeaderError {
    /// The header mapping is not 8-byte aligned. A caller bug: map the header region whole.
    Misaligned,
    /// The generation is zero or odd: RP1 has not published the header yet, or is
    /// publishing it again. Retry once RP1 reports the window ready for a new request.
    NotPublished,
    /// A generation is published, but the magic, header size or layout version differ from
    /// this build's. RP1 runs a build with another header layout: boot the firmware and the
    /// reader from the same tree.
    Incompatible,
    /// The header was published for another note (its SHA-256 differs): RP1 runs firmware
    /// other than the one the note describes. Boot the firmware and its note from the same
    /// build.
    OtherFirmware,
    /// The header records accepted capabilities other than the caller's, or the caller's set
    /// has bits this build does not know. The startup negotiation and the header disagree:
    /// compare the request, the mailbox result and the header.
    Capabilities,
    /// The header belongs to another generation or boot than the session: RP1 started shared
    /// memory again after the session was read. Open a new session.
    OtherSession,
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Misaligned => "the shared-memory header mapping is misaligned",
            Self::NotPublished => "the shared-memory header is not published",
            Self::Incompatible => "the shared-memory header has another layout",
            Self::OtherFirmware => "the shared-memory header belongs to another firmware",
            Self::Capabilities => "the shared-memory header records other accepted capabilities",
            Self::OtherSession => "the shared-memory header belongs to another session",
        })
    }
}

impl core::error::Error for HeaderError {}
