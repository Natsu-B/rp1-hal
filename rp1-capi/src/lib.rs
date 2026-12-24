//! C ABI of the Linux client (`rp1.h`, `librp1`). See `docs/c-client.md`.
//!
//! The comments on exported items become the comments of the header, so they address C callers.
// The header states each function's contract once, for C callers.
#![allow(clippy::missing_safety_doc)]

mod deadline;
mod error;
mod handle;

pub use deadline::rp1_deadline_after_us;
pub use error::*;

use handle::Handle;
use rp1_linux::{Client, Firmware};
use rp1_proto::Message;
use std::ffi::{CStr, c_char, c_int, c_void};

/// A connection to the RP1 firmware.
pub struct Connection {
    _opaque: (),
}
impl Handle for Connection {
    type Object = Firmware;
}

/// The caller of one RPC.
pub struct RpcClient {
    _opaque: (),
}
impl Handle for RpcClient {
    type Object = Client<u32, u32>;
}

/// A message type: its id in the firmware's declaration and its size in bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MessageType {
    pub id: u64,
    pub size: usize,
}

/// The id of uint32_t messages, whose size is 4.
pub const RP1_TYPE_ID_U32: u64 = 0x4d2b_df19_3e85_26d1;
const _: () = assert!(RP1_TYPE_ID_U32 == <u32 as Message>::TYPE_ID);

/// Open the firmware that the boot device tree describes. Does not wait for RP1.
///
/// On success *out is a connection owned by the calling thread. Several connections may be open,
/// but only one per machine can be ready.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_open(out: *mut *mut Connection) -> c_int {
    status((|| {
        not_null(out, "out")?;
        let connection = handle::create(Firmware::open()?);
        // SAFETY: not null, and writable by the header's contract.
        unsafe { out.write(connection) };
        Ok(())
    })())
}

/// Start the shared memory of RP1 if necessary, and wait until it is ready.
///
/// Call it before rp1_client_open. On a ready connection it only checks the session. After
/// RP1_E_TIMEOUT, RP1_E_NOTIFY_LOST or RP1_E_NOT_READY, call it again with a new deadline. RP1 also
/// has a startup timeout of its own, which stays until the CM5 reboots: if RP1_E_TIMEOUT comes back
/// well before the deadline, reboot the CM5 instead of calling again.
///
/// RP1_E_BUSY means that another connection, or a client left open after its connection closed,
/// holds the RP1 interrupt, here or in another process. Retry when it is released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_wait_ready(rp1: *mut Connection, deadline_ns: u64) -> c_int {
    // SAFETY: null or open, by the header's contract.
    status(unsafe {
        handle::with(rp1, |firmware| {
            firmware.wait_ready_until(deadline::instant(deadline_ns)?)?;
            Ok(())
        })
    })
}

/// Close a connection. Its clients stay usable, in any order of closing.
///
/// The RP1 interrupt is released when the connection and all its clients are closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_close(rp1: *mut Connection) -> c_int {
    // SAFETY: null or open, by the header's contract.
    status(unsafe { handle::close(rp1) })
}

/// Open the RPC `name` of a ready connection. One client per RPC can be open on the machine.
///
/// The types must be the declared ones. This version supports only { RP1_TYPE_ID_U32, 4 }; another
/// id is RP1_E_UNSUPPORTED, and another size is RP1_E_INVALID. The name and the types are copied.
/// After RP1_E_BUSY, retry when the other client has closed. After RP1_E_NOT_READY, call
/// rp1_wait_ready first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_client_open(
    rp1: *mut Connection,
    name: *const c_char,
    request: *const MessageType,
    reply: *const MessageType,
    out: *mut *mut RpcClient,
) -> c_int {
    status((|| {
        not_null(name, "name")?;
        not_null(request, "request")?;
        not_null(reply, "reply")?;
        not_null(out, "out")?;
        // SAFETY: not null, and readable by the header's contract.
        let (name, request, reply) = unsafe { (CStr::from_ptr(name), *request, *reply) };
        let name = name.to_str().map_err(|_| invalid("name is not UTF-8"))?;
        check_u32(request, "request")?;
        check_u32(reply, "reply")?;
        // SAFETY: the handle is null or open, and `out` is writable, by the header's contract.
        unsafe {
            let client = handle::with(rp1, |firmware| Ok(firmware.client(name)?))?;
            out.write(handle::create(client));
        }
        Ok(())
    })())
}

/// Send one request and wait for its reply.
///
/// request_len must be the size of the request type, and reply_capacity at least the size of the
/// reply type. Neither buffer needs alignment, and they may overlap. *reply is written only on
/// success. An expired deadline sends nothing and returns RP1_E_TIMEOUT.
///
/// After RP1_E_INVALID, RP1_E_WRONG_THREAD or RP1_E_BUSY the request was not sent; after
/// RP1_E_BUSY, retry later. After any other error, including RP1_E_TIMEOUT and RP1_E_IO, the
/// outcome is unknown: RP1 may have executed the request, or may still execute it. Call again
/// only if running the request twice is harmless. A late reply is discarded and is never
/// returned for a later request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_client_call(
    client: *mut RpcClient,
    request: *const c_void,
    request_len: usize,
    reply: *mut c_void,
    reply_capacity: usize,
    deadline_ns: u64,
) -> c_int {
    status((|| {
        not_null(request, "request")?;
        not_null(reply, "reply")?;
        if request_len != size_of::<u32>() {
            return Err(invalid("request_len is not the size of the request type"));
        }
        if reply_capacity < size_of::<u32>() {
            return Err(invalid(
                "reply_capacity is less than the size of the reply type",
            ));
        }
        let end = deadline::instant(deadline_ns)?;
        // SAFETY: the handle is null or open, and the buffers are readable and writable for the
        // lengths checked above, by the header's contract.
        unsafe {
            let request = request.cast::<u32>().read_unaligned();
            let word = handle::with(client, |client| Ok(client.call_until(&request, end)?))?;
            reply.cast::<u32>().write_unaligned(word);
        }
        Ok(())
    })())
}

/// Close a client. A request that is still outstanding may still run on RP1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp1_client_close(client: *mut RpcClient) -> c_int {
    // SAFETY: null or open, by the header's contract.
    status(unsafe { handle::close(client) })
}

fn invalid(text: &str) -> Failure {
    Failure::new(RP1_E_INVALID, text)
}

fn not_null<T>(pointer: *const T, name: &str) -> Result<(), Failure> {
    if pointer.is_null() {
        return Err(invalid(&format!("{name} is NULL")));
    }
    Ok(())
}

fn check_u32(message: MessageType, name: &str) -> Result<(), Failure> {
    if message.id != RP1_TYPE_ID_U32 {
        return Err(Failure::new(
            RP1_E_UNSUPPORTED,
            &format!("the {name} type is not uint32_t, the only one supported"),
        ));
    }
    if message.size != size_of::<u32>() {
        return Err(invalid(&format!("the {name} type has the wrong size")));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
