# C client on Linux

`rp1-capi` builds `librp1`, a C interface to the [Linux client](../rp1-linux). This first step
calls a named RPC whose request and reply are `uint32_t`. Channels, rings, blocks and struct
messages are not available from C yet, and the interface [is not stable yet](stability.md).

**STATIC.** Host tests compile a C program that uses every symbol, build the example below and
check the error paths.

**HW, 2026-12-23 and 2026-12-24.** The example below made 1,000 RPCs to the
[dual-core](../examples/dual-core) image in each run, with no failure. The median round trip was
about 12 µs and the 99th percentile 13 µs or less. The error paths have not run on hardware.

## Build

Run these commands at the repository root. The program needs no Rust tool at run time.

```sh
cargo build --locked --release -p rp1-capi
cc -std=c11 -Wall -Wextra -Werror -Irp1-capi/include \
  rp1-capi/examples/ping.c target/release/librp1.a -o ping
```

To link the shared library instead, replace the second command. The loader must then find
`librp1.so` at run time, for example through `LD_LIBRARY_PATH`.

```sh
cc -std=c11 -Wall -Wextra -Werror -Irp1-capi/include \
  rp1-capi/examples/ping.c -Ltarget/release -lrp1 -o ping
```

On another machine, cross-compile a static program that runs on any aarch64 root file system.
CI runs these commands on Ubuntu with the packages `gcc-aarch64-linux-gnu` and
`libc6-dev-arm64-cross`. Do not use the musl target of the Rust clients: it gives no `librp1.so`,
and its `librp1.a` does not fit a glibc compiler.

```sh
rustup target add aarch64-unknown-linux-gnu
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
  cargo build --locked --release -p rp1-capi --target aarch64-unknown-linux-gnu
aarch64-linux-gnu-gcc -static -std=c11 -Wall -Wextra -Werror -Irp1-capi/include \
  rp1-capi/examples/ping.c target/aarch64-unknown-linux-gnu/release/librp1.a -o ping
```

## Run

[ping.c](../rp1-capi/examples/ping.c) calls the `ping` RPC of the
[dual-core firmware](../examples/dual-core). It needs what `linux-ping` needs: that firmware and
the boot note from the same build, and access to the `rp1:*` UIO devices as root or through the
[generated udev rules](getting-started.md#6-first-run-and-troubleshooting).

```sh
./ping 1000
```

The program prints `PING_RTT` with the round trip times, then
`EXAMPLE_END name=c-rpc result=PASS`. On a failure it names the function, the reason and the code.

## Use

[rp1.h](../rp1-capi/include/rp1.h) is the reference. The rules that shape a program are:

- **Order.** `rp1_open`, `rp1_wait_ready`, `rp1_client_open`, `rp1_client_call`. Close each handle
  exactly once, in any order. Closing `NULL` is harmless.
- **One thread.** A connection and its clients belong to the thread that opened the connection.
  Other threads get `RP1_E_WRONG_THREAD`, also when they close. Close the handles before that
  thread returns from its start function, not in a thread-local destructor.
- **Deadlines are absolute.** `rp1_deadline_after_us` makes one from a duration, and one deadline
  can bound several calls. They are approximate, and a signal does not end a wait.
- **After `fork`**, the child calls `exec` or `_exit` and nothing of this library.
- **An internal error aborts the process.**

## Errors

Functions return 0 or a negative `RP1_E_*` code. `rp1_last_error` returns the text of the
thread's last failure. What to do next depends on the function:

| Function | Code | Next step |
|---|---|---|
| `rp1_wait_ready` | `TIMEOUT`, `NOTIFY_LOST`, `NOT_READY` | Call it again with a new deadline. If `TIMEOUT` comes back well before the deadline, it is RP1's own startup timeout: reboot the CM5 |
| `rp1_wait_ready` | `BUSY` | Another connection, or a client that outlived one, holds the RP1 interrupt. Retry when it is released |
| `rp1_wait_ready` | `STARTUP` | Shared memory cannot be started or joined safely in this boot. Reboot the CM5 |
| `rp1_client_open` | `BUSY` | Another client has this RPC open. Retry when it has closed |
| `rp1_client_call` | `BUSY` | The request was not sent. Retry later |
| `rp1_client_call` | `INVALID`, `WRONG_THREAD` | The request was not sent. Fix the program |
| `rp1_client_call` | any other, including `TIMEOUT` | The outcome is unknown: RP1 may have run the request, or may still run it. Repeat it only if running it twice is harmless |
| any | `RESTARTED` | Close every handle and open again |
| any | `PEER_STOPPED`, `LINK_DOWN` | Reboot the CM5 |

The header describes the remaining codes. New versions may add codes, so treat an unknown
negative value as a failure.
