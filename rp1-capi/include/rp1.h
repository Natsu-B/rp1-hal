/*
 * C client of rp1-hal firmware for aarch64 Linux.
 *
 * Generated from rp1-capi. Do not edit.
 *
 * Results. A function that returns int returns 0 or a negative RP1_E_* code. Treat an unknown
 * negative value as a failure. rp1_last_error() describes the last failure of the calling thread.
 *
 * Handles. An rp1_t or rp1_client_t comes from a successful open, which writes *out only on
 * success. Close each handle exactly once; closing NULL does nothing and returns 0. A close that
 * returns RP1_E_WRONG_THREAD leaves the handle open. Any other close ends the handle, and no copy
 * of the pointer may be used afterwards.
 *
 * Threads. A connection and its clients belong to the thread that called rp1_open. In every other
 * thread a call with otherwise valid arguments returns RP1_E_WRONG_THREAD, also a close. Close the
 * handles before that thread returns from its start function or calls pthread_exit: no other
 * thread can, and until the process ends open handles keep their locks. Do not call the library
 * from the destructors of thread-local or pthread key data.
 *
 * Pointers. Each pointer argument must be valid and aligned for its type during the call, and no
 * other thread may write what a call reads or access what it writes. Inputs must be initialized,
 * also for a call that fails, because a call may read them before it checks the handle. Strings
 * are UTF-8 and end with a NUL. The library keeps no caller pointer after a call.
 *
 * Deadlines are absolute CLOCK_MONOTONIC times in nanoseconds; see rp1_deadline_after_us(). They
 * are approximate, and they bound the waits of a call, not its scheduling or system calls.
 *
 * Signals do not cancel a wait. No function is async-signal-safe: do not call one from a signal
 * handler, and do not longjmp out of one.
 *
 * After fork() the child must call exec or _exit soon and must not call any function of this
 * library, close included. Until then it can keep the connection's locks.
 *
 * Do not close the library's file descriptors, for example with close_range(). That releases its
 * locks while the handles can still write, so a second client could open the same endpoint.
 *
 * An internal error (a panic) aborts the process. It never unwinds into C.
 */

#ifndef RP1_H
#define RP1_H

#include <stddef.h>
#include <stdint.h>

/**
 * The id of uint32_t messages, whose size is 4.
 */
#define RP1_TYPE_ID_U32 5560783464435099345

/**
 * An argument is wrong. Nothing was done; fix the call.
 */
#define RP1_E_INVALID -1

/**
 * The handle belongs to another thread. Nothing was done, and the handle is unchanged.
 */
#define RP1_E_WRONG_THREAD -2

/**
 * A system call failed, or the UIO devices or the boot note are missing or do not match the
 * booted firmware. Check that the matching firmware is booted, and the permissions of its UIO
 * devices.
 */
#define RP1_E_IO -3

/**
 * The deadline passed, or RP1 reported its own startup timeout.
 */
#define RP1_E_TIMEOUT -4

/**
 * RP1 was ready at the deadline, but its interrupt had not arrived.
 */
#define RP1_E_NOTIFY_LOST -5

/**
 * Another process or handle owns the RP1 interrupt or the endpoint, or every request slot of
 * the RPC is outstanding.
 */
#define RP1_E_BUSY -6

/**
 * There is no session yet, or RP1 has not published its status words or its shared memory yet.
 */
#define RP1_E_NOT_READY -7

/**
 * The firmware declares no such RPC, or declares it with other message types or with rings that
 * do not pair.
 */
#define RP1_E_ENDPOINT -8

/**
 * The firmware, its boot note and this library do not match. Use builds from one source tree.
 */
#define RP1_E_INCOMPATIBLE -9

/**
 * The firmware or this library does not support the request.
 */
#define RP1_E_UNSUPPORTED -10

/**
 * RP1 refused to start shared memory, or this process cannot prove that starting or joining it is
 * safe. rp1_last_error() has the reason. Reboot the CM5.
 */
#define RP1_E_STARTUP -11

/**
 * An RP1 core stopped, panicked or faulted. Reboot the CM5.
 */
#define RP1_E_PEER_STOPPED -12

/**
 * The session is no longer valid, usually because RP1 restarted. Close every handle and open
 * again.
 */
#define RP1_E_RESTARTED -13

/**
 * RP1 is unreachable. Reboot the CM5.
 */
#define RP1_E_LINK_DOWN -14

/**
 * Any other failure. Treat it as fatal.
 */
#define RP1_E_OTHER -15

/**
 * A connection to the RP1 firmware.
 */
typedef struct rp1_t rp1_t;

/**
 * The caller of one RPC.
 */
typedef struct rp1_client_t rp1_client_t;

/**
 * A message type: its id in the firmware's declaration and its size in bytes.
 */
typedef struct {
    uint64_t id;
    size_t size;
} rp1_type_t;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Open the firmware that the boot device tree describes. Does not wait for RP1.
 *
 * On success *out is a connection owned by the calling thread. Several connections may be open,
 * but only one per machine can be ready.
 */
int rp1_open(rp1_t **out);

/**
 * Start the shared memory of RP1 if necessary, and wait until it is ready.
 *
 * Call it before rp1_client_open. On a ready connection it only checks the session. After
 * RP1_E_TIMEOUT, RP1_E_NOTIFY_LOST or RP1_E_NOT_READY, call it again with a new deadline. RP1 also
 * has a startup timeout of its own, which stays until the CM5 reboots: if RP1_E_TIMEOUT comes back
 * well before the deadline, reboot the CM5 instead of calling again.
 *
 * RP1_E_BUSY means that another connection, or a client left open after its connection closed,
 * holds the RP1 interrupt, here or in another process. Retry when it is released.
 */
int rp1_wait_ready(rp1_t *rp1,
                   uint64_t deadline_ns);

/**
 * Close a connection. Its clients stay usable, in any order of closing.
 *
 * The RP1 interrupt is released when the connection and all its clients are closed.
 */
int rp1_close(rp1_t *rp1);

/**
 * Open the RPC `name` of a ready connection. One client per RPC can be open on the machine.
 *
 * The types must be the declared ones. This version supports only { RP1_TYPE_ID_U32, 4 }; another
 * id is RP1_E_UNSUPPORTED, and another size is RP1_E_INVALID. The name and the types are copied.
 * After RP1_E_BUSY, retry when the other client has closed. After RP1_E_NOT_READY, call
 * rp1_wait_ready first.
 */
int rp1_client_open(rp1_t *rp1,
                    const char *name,
                    const rp1_type_t *request,
                    const rp1_type_t *reply,
                    rp1_client_t **out);

/**
 * Send one request and wait for its reply.
 *
 * request_len must be the size of the request type, and reply_capacity at least the size of the
 * reply type. Neither buffer needs alignment, and they may overlap. *reply is written only on
 * success. An expired deadline sends nothing and returns RP1_E_TIMEOUT.
 *
 * After RP1_E_INVALID, RP1_E_WRONG_THREAD or RP1_E_BUSY the request was not sent; after
 * RP1_E_BUSY, retry later. After any other error, including RP1_E_TIMEOUT and RP1_E_IO, the
 * outcome is unknown: RP1 may have executed the request, or may still execute it. Call again
 * only if running the request twice is harmless. A late reply is discarded and is never
 * returned for a later request.
 */
int rp1_client_call(rp1_client_t *client,
                    const void *request,
                    size_t request_len,
                    void *reply,
                    size_t reply_capacity,
                    uint64_t deadline_ns);

/**
 * Close a client. A request that is still outstanding may still run on RP1.
 */
int rp1_client_close(rp1_client_t *client);

/**
 * The deadline `us` microseconds from now, in CLOCK_MONOTONIC nanoseconds.
 *
 * It saturates at UINT64_MAX, which is over 500 years after boot. One deadline can bound several
 * calls. A deadline that has passed, such as 0, does not wait.
 */
uint64_t rp1_deadline_after_us(uint64_t us);

/**
 * The text of this thread's last failure, or "" before the first one.
 *
 * Every failing function sets it, except that a thread cannot see another thread's failures. A
 * call that succeeds leaves it unchanged. The string is UTF-8, belongs to the library and must
 * not be freed. The pointer is valid until the next failing call on this thread, or until the
 * thread starts to end. The wording may change between versions: test the error code, not the text.
 */
const char *rp1_last_error(void);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* RP1_H */
