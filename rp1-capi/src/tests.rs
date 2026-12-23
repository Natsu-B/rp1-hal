//! The exported functions, as far as they run without RP1.
use super::*;
use std::ptr::{null, null_mut};

const WORD: MessageType = MessageType {
    id: RP1_TYPE_ID_U32,
    size: 4,
};

fn last() -> String {
    // SAFETY: the pointer is this thread's string, copied before any other call.
    unsafe { CStr::from_ptr(rp1_last_error()) }
        .to_str()
        .unwrap()
        .to_owned()
}

/// `code` is the result of the last call, which failed with `expected` and `text`.
#[track_caller]
fn refused(code: c_int, expected: c_int, text: &str) {
    assert_eq!((code, last().as_str()), (expected, text));
}

#[test]
fn open_and_close_take_null() {
    unsafe {
        refused(rp1_open(null_mut()), RP1_E_INVALID, "out is NULL");
        let code = rp1_wait_ready(null_mut(), 0);
        refused(code, RP1_E_INVALID, "the handle is NULL");
        assert_eq!(rp1_close(null_mut()), 0);
        assert_eq!(rp1_client_close(null_mut()), 0);
    }
}

#[test]
fn client_open_checks_its_arguments() {
    // Never dereferenced; a refused call leaves it in place.
    let before = std::ptr::dangling_mut::<RpcClient>();
    let mut opened = before;
    let out = &raw mut opened;
    let check = |name: *const c_char, request, reply, out, expected, text| {
        // The arguments are checked before the handle.
        let code = unsafe { rp1_client_open(null_mut(), name, request, reply, out) };
        refused(code, expected, text);
    };
    let ping = c"ping".as_ptr();
    let word: *const MessageType = &WORD;
    let wide: *const MessageType = &MessageType { size: 8, ..WORD };
    let other: *const MessageType = &MessageType { id: 1, ..WORD };
    let unsupported = |name| format!("the {name} type is not uint32_t, the only one supported");
    for (name, request, reply, out, text) in [
        (null(), word, word, out, "name is NULL"),
        (ping, null(), word, out, "request is NULL"),
        (ping, word, null(), out, "reply is NULL"),
        (ping, word, word, null_mut(), "out is NULL"),
        (c"\xff".as_ptr(), word, word, out, "name is not UTF-8"),
        (ping, wide, word, out, "the request type has the wrong size"),
        (ping, word, wide, out, "the reply type has the wrong size"),
        (ping, word, word, out, "the handle is NULL"),
    ] {
        check(name, request, reply, out, RP1_E_INVALID, text);
    }
    let text = unsupported("request");
    check(ping, other, word, out, RP1_E_UNSUPPORTED, &text);
    let text = unsupported("reply");
    check(ping, word, other, out, RP1_E_UNSUPPORTED, &text);
    assert_eq!(opened, before);
}

#[test]
fn client_call_checks_its_buffers() {
    let (request, mut reply) = (7u32, 9u32);
    let input: *const c_void = (&raw const request).cast();
    let output: *mut c_void = (&raw mut reply).cast();
    let length = "request_len is not the size of the request type";
    let capacity = "reply_capacity is less than the size of the reply type";
    for (request, request_len, reply, reply_capacity, text) in [
        (null(), 4, output, 4, "request is NULL"),
        (input, 4, null_mut(), 4, "reply is NULL"),
        (input, 3, output, 4, length),
        (input, 5, output, 4, length),
        (input, 4, output, 3, capacity),
        (input, 4, output, 8, "the handle is NULL"),
    ] {
        let code =
            unsafe { rp1_client_call(null_mut(), request, request_len, reply, reply_capacity, 0) };
        refused(code, RP1_E_INVALID, text);
    }
    assert_eq!(reply, 9);
}

#[test]
fn another_thread_is_refused() {
    let mut rp1 = handle::hollow::<Connection>();
    let mut client = handle::hollow::<RpcClient>();
    let (rp1, client) = (rp1.as_mut_ptr() as usize, client.as_mut_ptr() as usize);
    let calls = move || {
        let (rp1, client) = (rp1 as *mut Connection, client as *mut RpcClient);
        let before = std::ptr::dangling_mut::<RpcClient>();
        let (mut opened, request, mut reply) = (before, 7u32, 9u32);
        let input: *const c_void = (&raw const request).cast();
        let output: *mut c_void = (&raw mut reply).cast();
        let ping = c"ping".as_ptr();
        let wrong = |code| {
            let text = "the handle belongs to the thread that opened the connection";
            refused(code, RP1_E_WRONG_THREAD, text);
            // The next call has to set the text again.
            assert_eq!(unsafe { rp1_open(null_mut()) }, RP1_E_INVALID);
        };
        unsafe {
            wrong(rp1_wait_ready(rp1, u64::MAX));
            wrong(rp1_client_open(rp1, ping, &WORD, &WORD, &mut opened));
            wrong(rp1_close(rp1));
            wrong(rp1_client_call(client, input, 4, output, 4, u64::MAX));
            wrong(rp1_client_close(client));
        }
        assert_eq!((opened, reply), (before, 9));
    };
    std::thread::spawn(calls).join().unwrap();
}
