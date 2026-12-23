# l2-startup: startup faults of wire 4 layout 2

**STATIC. No hardware run recorded; every expected result below is HYP until then.**

A normal client never posts a bad request, dies between its owner word and its request, or meets
an epoch that moves under it. These lab images and the `l2-startup` client produce each case once,
and [docs/protocol.md](../../docs/protocol.md) §4.1 says what must follow.

| Row | Image | Shows |
|---|---|---|
| H1, owner 0 | `l2-startup-poll` (default, `h1`) | proc0 ignores an inadmissible request and the same `enable` call then admits a normal IRQ client |
| H1, owner 1 | `l2-startup-wake` | the same with the vector on proc1 |
| H2 | `l2-startup-poll`, `h2` | a local `enable` timeout publishes nothing and a later call reaches Ready |
| H5 | `l2-startup-poll`, `h5` | new and old handles are refused at epochs 3/2, 4/2 and 4/4 with status still Ready |
| killed | `ping-poll`, unmodified | after a starter that died before posting, the next start fails at its deadline and posts nothing |

## The hooks

- **Ignore counter** (`ignored.rs`, H1). `enable` probes once between two WFEs and sleeps again
  only if the probe admitted nothing. A hook after each WFE return (rp1-rt's `test-hooks-wfe`)
  samples the request word and applies `rp1_proto::wake::startup_caps`, the admission test
  `enable` uses. Two samples in a row of the same inadmissible word enclose one probe that read it
  and refused it, and then the count rises. The doorbell, a handler entry or an empty probe alone
  does not count. The second return can be the 1 s heartbeat, so the count can follow the request
  by a second. The hook stores its LAB word with a readback and sends no event and no interrupt.
- **Repeated `enable`** (`poll/src/h2.rs`). The same PCIe object, IRQ and wait context, with a
  fresh deadline: 1 s for call 1, 120 s for each later one.
- **Epoch steps** (`poll/src/h5.rs`). Proc0 makes one store per command, reads both words back and
  acknowledges. It ignores the byte 0 lock on purpose and changes nothing else.
- **`l2-startup`** (in `ping-client`). Its raw link mapping takes byte 0 shared and, as a starter,
  byte 1 exclusive on one open file. It claims only a fresh link: epoch and boot epoch 2, status 0,
  request 0, owner word 0 or CLEAN.

| LAB word (`lab-word` name) | Writer | Use |
|---|---|---|
| `ready` | proc0 | H1: calls of `enable` entered |
| `command` | Linux | H5: the step wanted |
| `reply` | proc0 | H1: requests ignored. H5: the last step read back |

## Build

At the commit under test, in the repository root (`CARGO_BUILD_JOBS=2`):

```sh
out=$(mktemp -d)
target=${CARGO_TARGET_DIR:-"$PWD/target"}
image() {
    name=$1; package=$2; shift 2
    cargo rp1 build --locked -p "$package" --target thumbv7m-none-eabi --release "$@" &&
    cp "$target/thumbv7m-none-eabi/release/$package" "$out/$name.elf" &&
    cargo rp1 check "$out/$name.elf" --require-note-version 0x204 --hot-exits 0
}
image h1-poll l2-startup-poll
image h1-wake l2-startup-wake
image h2 l2-startup-poll --no-default-features --features h2
image h5 l2-startup-poll --no-default-features --features h5
image ping-poll ping-poll
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client -p linux-status --bins
```

Make one [RealOS boot set](../realos/README.md) per image with the matching `rp1boot`, and install
`l2-startup`, `ping-client` and `linux-status` together in the guest directory `B`. `l2-startup`
runs the `ping-client` next to it.

## Run

One cold boot per row. Capture UART0 and the console from before reset and disable every automatic
client: any earlier start spoils the row. Log in as root, load generic UIO and run `dmesg -n 1`.
H1 and H2 have to reach the client step within 120 s of `PLAT_INIT`. Reboot after H5 and after the
killed row; both leave the link unusable.

```sh
# H1, owner 0 (h1-poll), then on another boot owner 1 (h1-wake) with `wake`
"$B/l2-startup" h1 poll

# H2: only after UART0 shows `H2 call=1 result=Wait(Timeout) status=0`
"$B/ping-client" --test poll ready

# H5
"$B/ping-client" --test poll ready && "$B/l2-startup" h5; "$B/linux-status"

# killed, on ping-poll: the first command ends with SIGKILL
"$B/l2-startup" kill-starter; "$B/l2-startup" join 10
```

`h1` posts `0x52518000 | required_caps`, waits up to 5 s for the count, sets the owner word CLEAN
and then runs `ping-client --test MODE ready`, sampling the link words and the kernel's `rp1:irq`
event count beside it. It does not open the interrupt node.

## Pass lines

```text
H1_IGNORED owner=0 request=0x5251.... ignored_delta>=1 status_at_ignore=0 terminal=0
PING_READY mode=poll generation=G
H1 owner=0 ignored_delta>=1 status_at_ignore=0 terminal=0 enable_calls=1 first_scan=0 ready=1 ticket=T seq=T ack=T irq_delta>=1 irq_us<deadline_us
UART0: H1 call=1 result=Ok(G) status=1

UART0: H2 call=1 result=Wait(Timeout) status=0
UART0: H2 call=2 result=Ok(G) status=1
PING_READY mode=poll generation=G

H5 epoch=3 boot=2 status=1 fresh=Restarted old=Restarted
H5 epoch=4 boot=2 status=1 fresh=Restarted old=Restarted
H5 epoch=4 boot=4 status=1 fresh=TakeoverUnproven old=Restarted
H5_HELD ... status=1 changed=0          (after each of the three)
RP1_STATUS epoch=4 shm=Ready ...

KILLED_STARTER owner=1 request=0x0 status=0
JOIN owner=1 result=TakeoverUnproven deadline_us=10000000 elapsed_us>=10000000 requests=0x0 request=0x0 status=0
```

Cut both captures to the one boot and judge them:

```sh
python3 lab/l2-startup/verify.py h1 0 UART0 CONSOLE    # owner 1 for h1-wake
python3 lab/l2-startup/verify.py h2 UART0 CONSOLE
python3 lab/l2-startup/verify.py h5 CONSOLE
python3 lab/l2-startup/verify.py killed CONSOLE
```

Each prints one `L2_VERDICT row=... result=PASS|FAIL|UNDECIDED` line (exit 0, 1, 2). UNDECIDED
means that the case did not arise: the client of H2 came before the first timeout or after the
second, or H1's sampling missed the client's own post or ticket. Repeat the row.

## Limits

- `first_scan=0` is inferred: the client replaces the bad request only if its scans before that
  found status 0.
- `irq_us` and `deadline_us` count from the client's spawn. The client's own deadline starts later,
  so `irq_us < deadline_us` is on the safe side.
- `changed=0` compares the request, the owner words, the wake words, the generation, the caps and
  the core states with their values before the first step. A doorbell without a request would not
  show.
- `requests` in `JOIN` is the OR of samples about 0.2 ms apart.
- H2 does not cover a request that is first seen at the deadline; a host test does.
