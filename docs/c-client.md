# C client on Linux

`rp1-capi` builds `librp1`, a C interface to the [Linux client](../rp1-linux). This first step
calls a named RPC whose request and reply are `uint32_t`. The library cannot send or receive
struct messages or access channels, rings or blocks. The interface [is not stable yet](stability.md).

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

## Generate message declarations

**STATIC.** In a workspace with the [shared message package](declaration-and-note.md)
`msgs`, use the same public `Types` list as the firmware build script. Run the command with
the firmware's schema features, including `--no-default-features` and `--features <names>`
when needed. `c-header` requires Cargo 1.91 or later for `--target host-tuple`.
The command builds the library for the host and runs a helper linked to it.

```sh
cargo rp1 c-header --types msgs > messages.h
```

Include `messages.h` with `rp1.h` on the include path. Compile as C11 on a little-endian
target with 8-bit bytes, fixed-width integers and IEEE binary32 and binary64. The header
checks scalar widths, array and struct sizes and each member offset, including nested structs.
Tuple members are named `field_0`, `field_1` and so on.

For the example's `Target`, the header defines the C type `Target`, the constant
`RP1_TYPE_ID_TARGET` (`0xe2e69b610c850d35`) and the descriptor `target_type` of type
`const rp1_type_t`. A qualified key such as `msgs::Ack` gives `Ack`, `RP1_TYPE_ID_ACK`
and `ack_type`. Use distinct ASCII C identifiers for keys after removing qualifiers.
Avoid keywords, reserved names, standard header macros and the `rp1_` and `RP1_` prefixes
in keys and field names. Keys that differ only in case collide after conversion.
The [wire name and layout](protocol.md#6-型) determine the ID independently of the key.

The generated file describes the schema. The installed library still accepts only
`uint32_t` in both directions. For the example's `Ack` alias, `&ack_type` supplies a
word descriptor. A struct descriptor such as `&target_type` is unsupported.

## Run

[ping.c](../rp1-capi/examples/ping.c) calls the `ping` RPC of the
[dual-core firmware](../examples/dual-core). It needs what `linux-ping` needs: that firmware and
the boot note from the same build, and access to the `rp1:*` UIO devices as root or through the
[generated udev rules](getting-started.md#6-first-run-and-troubleshooting). A container must
bind-mount the host's `/dev/uioN` nodes.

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
- **After `fork`**, the child calls `exec` or `_exit` and nothing of this library. Daemonize
  before `rp1_open`. Until it calls one of them, the child also holds the locks of its parent.
- **Never close the library's file descriptors**, for example with `close_range`. That releases the
  locks while the handles can still write, so a second client could open the same endpoint.
- **`BUSY` can be transient** because of such a child. Retry until a deadline of your own.
- **A client that dies** may have had its last RPC run or not, and RP1 keeps the last command it
  received. The other [limits](protocol.md#42-初期化と失効) of a client's end also apply.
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
