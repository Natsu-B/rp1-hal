# client-crash: a Linux client killed at random, and its successor

**STATIC.** Not run on hardware yet.

One image, one boot. A client streams numbered messages to RP1 and takes RP1's numbered replies,
writes a block and calls an RPC. It is killed with SIGKILL at a random time, 2,000 times. Each time
the next client waits on the locks already and takes the endpoints over at once. RP1 and the
clients check that no message, reply, block or RPC reply has a wrong value, goes missing or steps
back beyond what [protocol.md](../../docs/protocol.md) §4.2 allows:

| Way | Check | Allowed after a kill |
|---|---|---|
| Linux → RP1 | RP1: the numbers count on by one | the new client repeats up to one batch (4), since the old one can end between the publication and its record |
| RP1 → Linux | client: the numbers count on by one | the new client misses up to one batch for each client that was killed inside a receive since the last recorded reply |
| block | RP1, on each call: the value is whole, never older than an earlier one nor than the call | a call left by a dead client can meet its successor's open write section |
| RPC | client: the reply names the block that this client has just written | the last call of a dead client may have run or not |

The clients keep their counts in a shared file that outlives them. `Wait::Poll` and `Wait::Irq`
clients come in pairs, so each kind follows each. Clients start eight at a time, so that most kills
come within 3 ms of the takeover.

**The control.** After the 2,000 kills one client publishes a batch without waking RP1 and puts the
old `HEAD` back, which is what a successor would see if the store of a dead client were still under
way. Its successor writes over the batch, and RP1 must report the gap.

## Build and run

```sh
cargo rp1 build --locked -p client-crash --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/client-crash --require-note-version 0x304 --hot-exits 0
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client --bin client-crash
```

Make a [RealOS boot set](../realos/README.md) with the matching `rp1boot`. Cold boot, capture UART0
and the console from before reset, and let no other client run first. As root, or as a user in the
`rp1` group, with generic UIO loaded:

```sh
dmesg -n 1
"$B/client-crash" run 2000
```

The run takes about a minute. It needs a new boot each time, because RP1 counts from zero. Cut both
captures to this boot and judge them:

```sh
python3 lab/client-crash/verify.py UART0 CONSOLE
```

## Pass lines

`verify.py` holds them. They were fixed before the first run.

- **FAIL**: any fault on RP1 or in a client, a repeat above 4, a control that RP1 does not catch,
  or any count that is negative or does not add up:
  - every message that a client recorded arrived, and every reply was taken or allowed as missed;
  - at most 4 repeats for each kill in a send, and at most 4 missed replies for each in a receive;
  - at least 4 messages from each client that RP1 saw, and one block for each loaded kill;
  - a call for every fourth block, except for clients killed in the block or the call, and at most
    one uncounted call for each kill in a call.
- **UNDECIDED**: the run did not do enough. Fewer than 2,000 kills, fewer than 90 % of them loaded,
  fewer than 20 in one of the four steps, a median of more than 1 ms from the kill to the
  successor's first endpoint, or a control that RP1 saw before the old `HEAD` was back. For the
  loaded kills there must also be as many clients on RP1, 4 checked replies each and one finished
  call for every four of them.
- **PASS** otherwise.

A kill is loaded if its client had finished at least one round. A round sends a batch if the ring has
room, receives once, writes the block and, for every fourth block, calls the RPC.

**What it shows.** 2,000 kills without a failure put a 95 % bound of 1.5·10⁻³ on the rate of a
failure per kill, under this load. It is evidence that the parts work together. It is weak evidence
on the order of posted stores, since most kills do not catch a store under way;
[takeover-q](../takeover-q/README.md) looks at that alone. It does not test a killed starter
([l2-startup](../l2-startup/README.md)), DMA, `fork` or a reload of RP1.
