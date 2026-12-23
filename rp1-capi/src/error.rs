//! Error codes and the calling thread's last failure.
use rp1_linux::{Error, PeerDown};
use rp1_proto::shm::{self, HeaderError};
use std::{
    cell::RefCell,
    ffi::{CString, c_char, c_int},
    fmt::Write,
};

/// An argument is wrong. Nothing was done; fix the call.
pub const RP1_E_INVALID: c_int = -1;
/// The handle belongs to another thread. Nothing was done, and the handle is unchanged.
pub const RP1_E_WRONG_THREAD: c_int = -2;
/// A system call failed, or the UIO devices or the boot note are missing or do not match the
/// booted firmware. Check that the matching firmware is booted, and the permissions of its UIO
/// devices.
pub const RP1_E_IO: c_int = -3;
/// The deadline passed, or RP1 reported its own startup timeout.
pub const RP1_E_TIMEOUT: c_int = -4;
/// RP1 was ready at the deadline, but its interrupt had not arrived.
pub const RP1_E_NOTIFY_LOST: c_int = -5;
/// Another process or handle owns the RP1 interrupt or the endpoint, or every request slot of
/// the RPC is outstanding.
pub const RP1_E_BUSY: c_int = -6;
/// There is no session yet, or RP1 has not published its status words or its shared memory yet.
pub const RP1_E_NOT_READY: c_int = -7;
/// The firmware declares no such RPC, or declares it with other message types or with rings that
/// do not pair.
pub const RP1_E_ENDPOINT: c_int = -8;
/// The firmware, its boot note and this library do not match. Use builds from one source tree.
pub const RP1_E_INCOMPATIBLE: c_int = -9;
/// The firmware or this library does not support the request.
pub const RP1_E_UNSUPPORTED: c_int = -10;
/// RP1 refused to start shared memory, or this process cannot prove that starting or joining it is
/// safe. rp1_last_error() has the reason. Reboot the CM5.
pub const RP1_E_STARTUP: c_int = -11;
/// An RP1 core stopped, panicked or faulted. Reboot the CM5.
pub const RP1_E_PEER_STOPPED: c_int = -12;
/// The session is no longer valid, usually because RP1 restarted. Close every handle and open
/// again.
pub const RP1_E_RESTARTED: c_int = -13;
/// RP1 is unreachable. Reboot the CM5.
pub const RP1_E_LINK_DOWN: c_int = -14;
/// Any other failure. Treat it as fatal.
pub const RP1_E_OTHER: c_int = -15;

/// What a failed call returns and what `rp1_last_error` then says.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) code: c_int,
    pub(crate) text: String,
}

impl Failure {
    pub(crate) fn new(code: c_int, text: &str) -> Self {
        Self {
            code,
            text: text.to_owned(),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let mut text = String::new();
        // Unlike `to_string`, this cannot panic; a failed format leaves a shorter text.
        let _ = write!(text, "{error}");
        Self {
            code: code(&error),
            text,
        }
    }
}

/// A new `rp1_linux::Error` variant is `RP1_E_OTHER` until it gets a code here.
fn code(error: &Error) -> c_int {
    match error {
        Error::InvalidDeadline => RP1_E_INVALID,
        Error::Io(_) => RP1_E_IO,
        Error::Timeout => RP1_E_TIMEOUT,
        Error::NotifyLost => RP1_E_NOTIFY_LOST,
        Error::Busy => RP1_E_BUSY,
        Error::NoSession | Error::NoStatus | Error::Header(HeaderError::NotPublished) => {
            RP1_E_NOT_READY
        }
        Error::NoSuchEndpoint | Error::WrongEndpoint | Error::InvalidPair { .. } => RP1_E_ENDPOINT,
        Error::Note(_)
        | Error::Header(_)
        | Error::RegionCount { .. }
        | Error::Abi { .. }
        | Error::Protocol(_) => RP1_E_INCOMPATIBLE,
        Error::Unsupported | Error::NoSharedMemory => RP1_E_UNSUPPORTED,
        Error::Startup(_) | Error::TakeoverUnproven => RP1_E_STARTUP,
        Error::PeerDown(PeerDown::Terminal { .. }) => RP1_E_PEER_STOPPED,
        Error::PeerDown(PeerDown::Restarted) => RP1_E_RESTARTED,
        Error::PeerDown(PeerDown::LinkDown) | Error::Shm(shm::Error::LinkLost) => RP1_E_LINK_DOWN,
        _ => RP1_E_OTHER,
    }
}

thread_local! {
    static LAST: RefCell<CString> = RefCell::default();
}

/// The return value of a call; a failure also becomes this thread's last error.
pub(crate) fn status(result: Result<(), Failure>) -> c_int {
    let Err(Failure { code, text }) = result else {
        return 0;
    };
    let text = CString::new(text.replace('\0', "?")).unwrap_or_default();
    // Fails only while the thread's locals are destroyed; the code still reports the failure.
    let _ = LAST.try_with(|last| last.replace(text));
    code
}

/// The text of this thread's last failure, or "" before the first one.
///
/// Every failing function sets it, except that a thread cannot see another thread's failures. A
/// call that succeeds leaves it unchanged. The string is UTF-8, belongs to the library and must
/// not be freed. The pointer is valid until the next failing call on this thread, or until the
/// thread starts to end. The wording may change between versions: test the error code, not the text.
#[unsafe(no_mangle)]
pub extern "C" fn rp1_last_error() -> *const c_char {
    LAST.try_with(|last| last.borrow().as_ptr())
        .unwrap_or(c"".as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp1_linux::{CoreState, PairFault, Protocol, lease::LeaseError};
    use rp1_proto::{note, wake::StartupError};
    use std::{ffi::CStr, io};

    fn last() -> String {
        // SAFETY: the pointer is this thread's string, copied before any other call.
        unsafe { CStr::from_ptr(rp1_last_error()) }
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn errors_have_their_documented_codes() {
        let terminal = PeerDown::Terminal {
            core: 1,
            state: CoreState::Panicked,
            reason: 3,
        };
        let pair = Error::InvalidPair {
            name: "ping".into(),
            reason: PairFault::Cores,
        };
        let protocol = Protocol::Status { status: 2 };
        for (error, expected) in [
            (Error::InvalidDeadline, RP1_E_INVALID),
            (Error::Io(io::ErrorKind::NotFound.into()), RP1_E_IO),
            (Error::Timeout, RP1_E_TIMEOUT),
            (Error::NotifyLost, RP1_E_NOTIFY_LOST),
            (Error::Busy, RP1_E_BUSY),
            (Error::NoSession, RP1_E_NOT_READY),
            (Error::NoStatus, RP1_E_NOT_READY),
            (Error::Header(HeaderError::NotPublished), RP1_E_NOT_READY),
            (Error::NoSuchEndpoint, RP1_E_ENDPOINT),
            (Error::WrongEndpoint, RP1_E_ENDPOINT),
            (pair, RP1_E_ENDPOINT),
            (
                Error::Note(note::Error::Missing { kind: note::LINK }),
                RP1_E_INCOMPATIBLE,
            ),
            (
                Error::Header(HeaderError::OtherFirmware),
                RP1_E_INCOMPATIBLE,
            ),
            (
                Error::RegionCount { header: 1, note: 2 },
                RP1_E_INCOMPATIBLE,
            ),
            (Error::Abi { firmware: 1 }, RP1_E_INCOMPATIBLE),
            (Error::Protocol(protocol), RP1_E_INCOMPATIBLE),
            (
                Error::Protocol(Protocol::SafeState { word: 0x16 }),
                RP1_E_INCOMPATIBLE,
            ),
            (Error::Lease(LeaseError::Lost), RP1_E_OTHER),
            (Error::Unsupported, RP1_E_UNSUPPORTED),
            (Error::NoSharedMemory, RP1_E_UNSUPPORTED),
            (Error::Startup(StartupError::Initialization), RP1_E_STARTUP),
            (Error::TakeoverUnproven, RP1_E_STARTUP),
            (Error::PeerDown(terminal), RP1_E_PEER_STOPPED),
            (Error::PeerDown(PeerDown::Restarted), RP1_E_RESTARTED),
            (Error::PeerDown(PeerDown::LinkDown), RP1_E_LINK_DOWN),
            (Error::Shm(shm::Error::LinkLost), RP1_E_LINK_DOWN),
            (Error::PeerDown(PeerDown::Supervisor), RP1_E_OTHER),
            (Error::Shm(shm::Error::Corrupt), RP1_E_OTHER),
        ] {
            let text = error.to_string();
            assert_eq!(status(Err(error.into())), expected, "{text}");
            assert_eq!(last(), text);
        }
    }

    #[test]
    fn the_last_error_survives_success_and_is_per_thread() {
        assert_eq!(last(), "");
        assert_eq!(status(Err(Failure::new(RP1_E_INVALID, "first"))), -1);
        assert_eq!(status(Ok(())), 0);
        assert_eq!(last(), "first");
        std::thread::spawn(|| {
            assert_eq!(last(), "");
            status(Err(Failure::new(RP1_E_BUSY, "other")));
            assert_eq!(last(), "other");
        })
        .join()
        .unwrap();
        assert_eq!(last(), "first");
        status(Err(Failure::new(RP1_E_OTHER, "a\0b")));
        assert_eq!(last(), "a?b");
    }
}
