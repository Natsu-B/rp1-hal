# l2-startup: startup faults of wire 4 layout 3

**HW, 2026-12-24.** The rows H1 (both vector owners), H2, H5 and attach passed on wire 4 layout 2.
**STATIC.** The rows killed and posted passed too, but with an `rp1-linux` that did not take a start
over. They expect the takeover now, and no run of that is recorded.

A normal client never posts a bad request, dies between its owner word and its request, or meets
an epoch that moves under it. These lab images and the `l2-startup` client produce each case once,
and [docs/protocol.md](../../docs/protocol.md) §4.1 says what must follow.

| Row | Image | Shows |
|---|---|---|
| H1, owner 0 | `l2-startup-poll` (default, `h1`) | proc0 ignores an inadmissible request and the same `enable` call then admits a normal IRQ client |
| H1, owner 1 | `l2-startup-wake` | the same with the vector on proc1 |
| H2 | `l2-startup-poll`, `h2` | a local `enable` timeout publishes nothing and a later call reaches Ready |
| H5 | `l2-startup-poll`, `h5` | new and old handles are refused at epochs 3/2, 4/2 and 4/4 with status still Ready, ring no startup doorbell and leave the link words as they were |
| killed | `ping-poll`, unmodified | after a starter that died before posting, the next start posts its own request, reaches Ready and leaves the owner word CLEAN |
| posted | `pm-instrument`, unmodified | after a starter that died between its request and its doorbell, the next start posts it again, rings and reaches Ready |
| attach | `ping-wake`, unmodified | after a client that died between its seq commit and its doorbell, the open of the next client wakes RP1: with the Linux → RP1 ring empty (`tx`) and with the RP1 → Linux ring full (`credit`) |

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
  acknowledges. It ignores the byte 0 lock on purpose. After the normal start proc0 turns its
  doorbell interrupt off, so a doorbell that a refused client rings stays latched in `PROC0_INTF`
  for Linux to read.
- **`l2-startup`** (in `ping-client`). Its raw link mapping takes byte 0 shared and, as a starter,
  byte 1 exclusive on one open file. It claims only a fresh link: epoch and boot epoch 2, status 0,
  request 0, owner word 0 or CLEAN. It refuses a firmware whose note has no LAB record, and the
  rows H1, H2 and H5 also check the image word before their first store.

| LAB word (`lab-word` name) | Writer | Use |
|---|---|---|
| `ready` | proc0 | H1, H2: calls of `enable` entered |
| `command` | Linux | H5: the step wanted |
| `reply` | proc0 | H1: requests ignored. H2: timeouts logged. H5: the last step read back |
| `nonce` | proc0 | H1, H2: RP1's clock at the entry of the current call |
| `control` | proc0 | the image: `L2H1`, `L2H2` or `L2H5` in ASCII |

## Build

At the commit under test, in the repository root (`CARGO_BUILD_JOBS=2`):

```sh
out=$(mktemp -d)
target=${CARGO_TARGET_DIR:-"$PWD/target"}
image() {
    name=$1; package=$2; shift 2
    cargo rp1 build --locked -p "$package" --target thumbv7m-none-eabi --release "$@" &&
    cp "$target/thumbv7m-none-eabi/release/$package" "$out/$name.elf" &&
    cargo rp1 check "$out/$name.elf" --require-note-version 0x304 --hot-exits 0
}
image h1-poll l2-startup-poll
image h1-wake l2-startup-wake
image h2 l2-startup-poll --no-default-features --features h2
image h5 l2-startup-poll --no-default-features --features h5
image ping-poll ping-poll
image ping-wake ping-wake
image pm-instrument pm-instrument
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client -p linux-status --bins
```

Make one [RealOS boot set](../realos/README.md) per image with the matching `rp1boot`, and install
`l2-startup`, `ping-client` and `linux-status` together in the guest directory `B`. `l2-startup`
runs the `ping-client` next to it.

## Run

One cold boot per row. Capture UART0 and the console from before reset and disable every automatic
client: any earlier start spoils the row. Log in as root, load generic UIO and run `dmesg -n 1`.
Run H1 within 100 s of `PLAT_INIT` and H2 within 100 s of its first timeout. The client reads the
age of the `enable` call from RP1's heartbeat and prints `L2_MISSED` without a store if too little
is left. H5 leaves the link unusable. After an H1 that failed or was interrupted past its claim, the
inadmissible request can still be posted. Reboot after either.

```sh
# H1, owner 0 (h1-poll), then on another boot owner 1 (h1-wake) with `wake`
"$B/l2-startup" h1 poll

# H2: checks that proc0 has logged one timeout and is in call 2, then runs ping-client
"$B/l2-startup" h2

# H5
"$B/ping-client" --test poll ready && "$B/l2-startup" h5; "$B/linux-status"

# killed, on ping-poll: the first command ends with SIGKILL
"$B/l2-startup" kill-starter; "$B/l2-startup" join 10
```

```sh
# posted, on pm-instrument: the first command ends with SIGKILL
"$B/l2-startup" kill-starter posted; "$B/l2-startup" join-posted 10
```

`kill-starter posted` marks the owner word DIRTY, stores the request that the product posts for this
firmware with a readback, and kills itself instead of ringing. The image must have no heartbeat on
proc0: the tick of `ping-poll` and `ping-wake` ends proc0's WFE every second, and proc0 then finds
the request without a doorbell. `pm-instrument` waits in `enable_on_request`, which has no deadline
either. `join-posted` first watches for 3 s that the status stays 0, or the row is UNDECIDED,
because another event woke proc0. Then it is `join`. After Ready, `pm-instrument` waits for its own
client.

**The control is required** for both rows, each on its own boot: the same row with the
[control client](#the-control-client) must end in `TakeoverUnproven` at the deadline with the owner word still DIRTY,
and the verifier must print FAIL. Without it a PASS does not show that the next client started RP1.

```sh
# attach, on ping-wake: each attach-dead ends with SIGKILL
"$B/ping-client" --test wake ready
"$B/l2-startup" attach-dead tx; "$B/l2-startup" attach tx
"$B/l2-startup" attach-dead credit; "$B/l2-startup" attach credit
```

`attach-dead` lets the product client bring RP1 to sleep on `channel`: one echo leaves the request
ring empty, and `depth + 1` requests with no reply taken leave the reply ring full. It then takes
the ring's lock, stores SEQ = arm through a raw mapping with a readback, and kills itself. The
product commits the same word at this point and rings next. `attach` first watches the ticket for
3 s: RP1 must keep it, or the row is UNDECIDED, because another event woke RP1. Then it opens the
channel with `rp1-linux` and waits up to 1 s for a new arm before it sends or receives anything, so
only the open can have woken RP1. Last it does one echo (`tx`) or takes the replies in order
(`credit`). The new arm must come within 5 ms, or the row is UNDECIDED: that is 50 of the client's
100 us looks and 1/200 of the 1 s heartbeat, which can wake RP1 too.

**The control is required**: the same row with the [control client](#the-control-client) must report `woken=0` on both sides. Without it a PASS does
not show that the open woke RP1.

`h1` posts `0x52518000 | required_caps` and waits up to 5 s for the count. It sets the owner word
CLEAN only if the doorbell readback, the owner word, the request, the status, PCIe and the identity
are all as expected. Then it runs `ping-client --test MODE ready` and samples the link words and
the kernel's `rp1:irq` event count beside it, without opening the interrupt node. The client arms
ticket T after it has opened the listener, and RP1 commits SEQ = T before it pulses. So only a rise
over the last count read with T armed and SEQ not yet T counts, and a rise between the spawn and
that count shows as `early`. The sampling goes on after the client has exited, up to 10 s from the
arm.

### The control client

`control.patch` takes two repairs out of `rp1-linux`: the takeover from a dead starter, and the
check at open for a doorbell that was never rung. An older `rp1-linux` cannot serve as the control,
since it reads another wire layout. In a second worktree at the commit under test:

```sh
git apply lab/l2-startup/control.patch
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client --bins
```

Install its `l2-startup` and `ping-client` in a guest directory of their own.

## Pass lines

```text
H1_IGNORED owner=0 request=0x52518003 ignored_delta>=1 status_at_ignore=0 terminal=0
PING_STARTUP ... result=Ok(G)
PING_READY mode=poll generation=G
H1 owner=0 ignored_delta>=1 status_at_ignore=0 terminal=0 enable_calls=1 posted=0x5251000b ready=1 ticket=T seq=T ack=any early=0 irq_delta>=1 irq_us<10000000
UART0: H1 call=1 result=Ok(G) status=1
(owner 1: mode=wake, request=0x52518007, posted=0x5251000f)

UART0: H2 call=1 result=Wait(Timeout) status=0
H2_GATE timeouts=1 request=0x0 status=0
PING_STARTUP ... result=Ok(G)
PING_READY mode=poll generation=G
UART0: H2 call=2 result=Ok(G) status=1

PING_STARTUP ... result=Ok(G)
PING_READY mode=poll generation=G
H5_START generation=G changed=0
H5 epoch=3 boot=2 status=1 fresh=Restarted old=Restarted
H5 epoch=4 boot=2 status=1 fresh=Restarted old=Restarted
H5 epoch=4 boot=4 status=1 fresh=TakeoverUnproven old=Restarted
H5_HELD epoch boot status=1 changed_step=0 changed_fresh=0 changed_old=0 doorbell=0   (after each H5 line)
RP1_STATUS epoch=4 shm=Ready shm_generation=G ...

KILLED_STARTER owner=1 request=0x0 status=0
JOIN owner_before=1 result=Ok(G) deadline_us=10000000 elapsed_us<=1000000 requests=0x5251000b owners=0x3 samples=N max_gap_us=M owner_after=2 request=0x5251000b status=1

KILLED_STARTER owner=1 request=R status=0      (R is 0x5251 and the caps, 0x5251000b here)
POSTED_QUIET quiet_us>=3000000 request=R status=0
JOIN owner_before=1 result=Ok(G) deadline_us=10000000 elapsed_us<=1000000 requests=R owners=0x3 samples=N max_gap_us=M owner_after=2 request=R status=1

PING_STARTUP ... result=Ok(G)
PING_READY mode=wake generation=G
ATTACH_DEAD side=tx ticket=T seq=T ack=A used=0
ATTACH side=tx ticket=T quiet_us>=3000000 woken=1 wake_us<=5000 messages=ok
ATTACH_DEAD side=credit ticket=C seq=C ack=B used=8
ATTACH side=credit ticket=C quiet_us>=3000000 woken=1 wake_us<=5000 messages=ok
```

Cut both captures to the one boot and judge them:

```sh
python3 lab/l2-startup/verify.py h1 0 UART0 CONSOLE    # owner 1 for h1-wake
python3 lab/l2-startup/verify.py h2 UART0 CONSOLE
python3 lab/l2-startup/verify.py h5 CONSOLE
python3 lab/l2-startup/verify.py killed CONSOLE
python3 lab/l2-startup/verify.py posted CONSOLE
python3 lab/l2-startup/verify.py attach CONSOLE
```

Each prints one `L2_VERDICT row=... result=PASS|FAIL|UNDECIDED` line (exit 0, 1, 2). The lines of a
row must come once each and in this order. UNDECIDED means that the case did not arise or was not
caught: an `L2_MISSED` line, an H1 whose ticket, publication or interrupt baseline was not sampled
or whose interrupt count was seen after 10 s, a killed or posted row that reached Ready after more than 1 s, or an attach row whose `wake_us` is over 5000.
Repeat the row on a new boot.

## What a PASS leaves open

- **H1.** The count shows a refusal, not that the kick caused the probe: a heartbeat can do that
  too. The client replaces the bad request only if its scans before that found status 0. An
  interrupt between the last sample of the count and the SEQ store, a few sampling steps, would
  still be credited to the ticket.
- **H2.** A request that is first seen at the deadline is not covered; a host test does that.
- **H5** (`claim=final-words,latched-doorbell`). `changed_*` compares the listed words with their
  values before the first handle was opened: ABI, request, generation, owner words 1 and 3, caps,
  wake words and core states. A store that is undone within one call, or that repeats the value
  already there, does not show. The DDR header is not compared. rp1-linux's host tests trace
  the stores of the refused paths. The doorbell of pin 26 stays latched, so a ring at any time shows.
- **killed and posted.** `requests` and `owners` are the OR of samples taken without a pause from
  before the call until after it, with the longest gap in `max_gap_us`. The number of posts and
  doorbells does not show. A host test counts them. On `ping-poll` the 1 s heartbeat can wake proc0
  too, so only the posted row, on an image without one, shows that the doorbell started RP1.
