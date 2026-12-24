# Firmware API changes for v0.2

STATIC

- **STATIC.** `[package.metadata.rp1.safety]` takes `lease_ms`: Linux arms the safety outputs and RP1
  forces them safe once the client's last feed is older than that, whatever ended the client. New are
  `rp1_linux::lease` (`Firmware::lease`, `Firmware::trip`, `Monitor::trip`) and
  `rp1_hal::safety::Safe<_, Leased>`, whose `drive` takes the arm a set-point was computed for. See
  [safety.md](safety.md) §1.1. An image without `lease_ms` keeps its size and its handlers. Host tests;
  no hardware run, so its time bounds are HYP.
  - The NOTE of an image with a lease has a new form of the `SAFETY` record. Clients and tools built
    before this change refuse that note. The version stays `0x0204`.

- **Breaking. STATIC.** With the lease:
  - `rp1_linux::Error` has `Lease`, and `Protocol` has `SafeState`. Both enums are
    `#[non_exhaustive]`.
  - `rp1_proto::note::SafetyRecord` has the field `lease`.
  - `rp1_hal::safety::Safe` and `SafeSlot` have a last type parameter with a default. `Safe<T>` and
    `SafeSlot<T, CORE>` mean what they did.
  - `rp1_proto::safety::lease` (unstable): a request ends with `ArmError::Refused` when its arm ends
    unseen. Before, one `arm` call asked for the next offer and could release the outputs twice.
    `take` and `read_trip` return an error for a state they do not know, not `None`.
  - `rp1_proto::note::Note::parse` refuses a note with a region on the lease monitor's core.

- **STATIC.** `cargo rp1 c-header --types msgs` writes a [C11 header](c-client.md#generate-message-declarations)
  from the shared `msgs::Types` list. It includes layout checks, type IDs and `rp1_type_t`
  descriptors. The C ABI is unchanged. RPC still requires `uint32_t` requests and replies.

- **STATIC.** `rp1_build::configure_messages::<msgs::Types>()` registers a shared message list.
  Alternate manifests accept the result of `message_types`. Existing manual entry points remain available.
  `rp1_build::messages!` is `rp1_proto::messages!`: a build script that lists only scalars and arrays needs no
  `rp1-proto` build dependency.

- **STATIC.** `#[derive(rp1_proto::Message)]` accepts `#[message(name = "acme.Target.v1")]`.
  The name replaces the Rust path in the type ID. Existing derives keep their IDs.
  `rp1_proto::messages!` lists scalars, arrays and recursively named structs for export.
  See [protocol.md §6](protocol.md#6-型) for the algorithm and migration rules.

- **STATIC.** `cargo rp1 check` and `cargo rp1 build` apply the rules and limits listed in
  [safety.md](safety.md) section 4 to an image whose NOTE declares safety outputs. New
  failures, in the functions the two SysTick handlers reach: an indirect branch, an exit that
  does not restore the lr saved on entry, a branch table entry outside its function, and a
  data address in the image that is neither resident nor on the link page. The bytes that a load
  or store reaches at a constant offset from an address are held to the same, and so are
  addresses in core-local memory or the image's part of shared SRAM that no section has. A
  function that raises sp, or runs a conditional instruction, between two parts of its prologue
  is refused. The check accepts
  the shapes the compiler gives the gate and refuses others, correct or not. The generated
  `TABLE` and `OUTPUTS` must be in `.shared`, with the table pointing into the rows. A terminal
  operation with the hook folded in is still not walked. Host tests with saved images; no
  hardware run.

- **STATIC.** Opening an IRQ ring, channel or ticketed RPC in `rp1-linux` now rings RP1 whenever the
  former client left a spent, unacknowledged ticket, also if the Linux → RP1 ring is empty or the
  RP1 → Linux ring is full. Before, a client that died between its seq commit and its doorbell
  could leave RP1 asleep, and the next client's messages or credit did not wake it. The check runs
  at open only. See [protocol.md](protocol.md) §3.3. Host tests; HW, 2026-12-24.

- **Breaking. STATIC.** `rp1-linux` `Block::begin_write` on a `writer = "linux"` block returns
  `Err(Busy)` while the sequence is odd, as it already did for `writer = "both"`. Before, a client
  that replaced only a part of the value could publish words that a killed writer had left. `write`
  still repairs the block, and `unsafe reclaim` closes the section as it is. Host tests.

- **Breaking. STATIC.** `rp1_proto::shm::BlockWriter` is not `Send`: a write section ends on the
  thread that opened it.

- **STATIC.** `rp1-linux` checks the link generation again after it has locked an endpoint and
  before it reads the endpoint's indices. An open during which shared memory was started again
  returns `PeerDown(Restarted)`. Host test.

- **STATIC.** `cargo rp1 bundle` without `--loader` fails if the output directory already holds
  `rp1boot.img`. The old loader was left there and missing from `manifest.txt`. Host test.

- **STATIC.** `cargo rp1 bundle --config-extra` refuses `kernel_address` and `enable_uart`, and
  ignores leading whitespace when it looks for refused keys. Host test.

- **STATIC.** rp1boot logs the AON pull layout it selected from the firmware DTB. It does not
  compare the layout with the chip stepping.

- **STATIC.** `cargo rp1 check --dtb` fails if the DTB has no supported BCM2712 AON pinctrl
  compatible. rp1boot already stops on such a DTB. Host test.

- **STATIC.** rp1boot stops before RP1 starts if the initramfs or the loader's own memory
  overlaps `/memreserve/` or an enabled `/reserved-memory` range. Before, only the kernel and
  the final DTB were checked. A reservation of size 0 covers nothing and is ignored, also in the
  final DTB check (`cargo rp1 check --dtb`, `RP1_BOARD_DTB`). Host test.

- **STATIC.** `adc::Parts::init` returns `Timeout` if the core stalls for more than about 35 minutes
  while it waits for READY. Before, it panicked. Not tested.

- **STATIC.** [GPIO edge events](interrupts.md#gpio-の時刻付きエッジ) retain eight timestamped observations per pin and report evictions on read. HW, 2026-12-23 and 2026-12-24.

- **STATIC.** On `rp1-linux` poll rings with spin enabled, a waiting `recv` can now report
  `PeerDown::Terminal` before a final message. The next `recv` delivers it, as with
  zero-spin and IRQ waits. With an empty ring, a core that stops during the spin is reported
  within about 1 ms instead of at the end of the spin. Host tests; the core stop also HW,
  2026-12-24.

- **Breaking. STATIC.** Wire 4 layout 2 replaces NOTE schema 3. Rebuild the firmware, the
  loader, the Linux clients and the guest and lab tools together. The NOTE readers and
  the Linux clients refuse the other wire.
  - The NOTE, the DT's `rp1,abi`, the status words, `LINK_WAKE` and the DDR header carry one
    version, `0x0204`. The declaration `schema` is 4 (or absent).
  - `cargo rp1 check --require-schema` is now `--require-note-version` (`0x204`).
  - NOTE records: `LINK` has a new form with per-core routes. `PLATFORM` replaces `SERVICES` and
    `SCMI_WAIT_ALARMS`, and `SAFETY` replaces `SAFETY_OUTPUTS`. Both are mandatory. The retired
    record kinds 0x25 to 0x27 are refused.
  - Link page: shared regions start at 0x200, at most 32 of them, and startup clears the words
    below. The overlay has an `rp1:doorbell` node only if a doorbell is declared.
  - The loader must clear link offsets 0x000 through 0x047, including EPOCH and ABI,
    before writing the handoff. Clients require epoch 2 for writable access and Ready
    joins. A later stable epoch gives `TakeoverUnproven`. Status remains readable.
  - Startup uses one tagged request word. Invalid or unsupported requests are ignored.
    `StartupError::InvalidRequest`, `StartupError::Unsupported` and `SessionError::Unsupported`
    are removed. Before window programming, timeout and NotReady leave the request
    posted and status zero. Retry with a fresh deadline.
  - A firmware `enable` that expires before window programming no longer publishes its timeout. A
    client that arrives later waits until its own deadline, and `linux-status` then shows
    `shm=NotEnabled`. Layout 1 returned `Err(Timeout)` at once and showed `shm=Error(20)`.
    (**HW, 2026-12-23, 1 boot per layout.**)
  - `wait_ready` uses `Wait::Irq`. Use `wait_ready_until_with(end, Wait::Poll)` to poll
    startup and endpoints without a listener. Changing mode after success or using a
    poll session with `WaitSet` returns `Unsupported`.
  - A starter killed at any point no longer blocks startup. The next client that takes the
    startup lock reads the status again and, if there is no result, posts the request and rings.
    Without a result by the deadline it returns `Timeout` and can try again. A DIRTY listener
    also allows IRQ reconnects, as on wire 3. This crash policy and layout 2 are still
    provisional. Host tests; no hardware run.
  - Lab images declare the LAB window (0x3ec0, 64 B). The loader clears it before RP1 starts,
    and Linux reaches its words with `lab-word`.

- **STATIC.** New crate `rp1-capi`: a [C client](c-client.md) (`rp1.h`, `librp1`) that calls
  named `uint32_t` RPCs from Linux. It is not covered by the stability promise yet. Host tests; the
  RPC example also HW, 2026-12-23 and 2026-12-24.

- **STATIC.** A UART IRQ flush reads BUSY once more at expiry and succeeds
  if the last stop bit has left the wire. Host test.

- **STATIC.** An admitted SPI IRQ flush samples the wire once more on timeout.
  An idle bus succeeds without cancellation. A fresh device error takes precedence
  over the timeout. Host test.

- **STATIC.** Managed IRQ waits preserve a completed probe result if alarm
  retirement fails. The next arm retries retirement and reports `AlarmUnavailable`
  if it still fails. Host test with a stuck alarm bit.

- **STATIC.** `wait_ready` now returns `NoStatus` when the ABI word lacks the `RL` tag. `Monitor` returns `NoStatus` for an odd epoch with a foreign ABI (all ones still means `LinkDown`).

- **STATIC.** [`timer::Periodic`](wait-modes.md#periodic-waits) waits on an absolute schedule and reports skipped periods. HW, 2026-12-23.

- **STATIC.** Breaking change for exhaustive matches. The following enums now
  use `#[non_exhaustive]`. Downstream matches need a wildcard arm.
  - `rp1-hal` — `cold::ColdError`, `i2c::Event`, `Error`, `pio::DeadManError`,
    `pio::Rearm`, `pio::Feed`, `pio::InstallError`, `pio::BuildError`,
    `platform::InitError`, `platform::ScmiNotReady`, `platform::EnableError`,
    `platform::StartupEnableError`, `safety::SetupError`, `safety::PinRegister`,
    `safety::Phase`, `safety::Refused`, `scmi::RelayState`, `systick::Error`.
  - `rp1-rt` — `LaunchError`.
  - `rp1-link` — `OpenError`, `OpenUntilError`, `notify::VectorError`, `WaitError`.
  - `rp1-proto` — `bundle::Error`, `note::Error`, `safety::gate::Refused`,
    `safety::lease::State`, `safety::lease::Reason`,
    `safety::lease::ArmError`, `shm::Error`, `shm::HeaderError`, `shm::ReadError`,
    `status::PcieState`, `status::ScmiState`, `status::CoreState`, `wake::SessionError`.
  - `rp1-linux` — `Error`, `PairFault`, `Protocol`, `PeerDown`, `ShmState`, `Health`.

- **STATIC.** Fix: UART embedded-io reads (polling and blocking), blocking writes and
  flushes, and ADC blocking `read` and `read_temperature` report admission errors before
  a zero or out-of-range configured timeout. These include a UART in reset, a busy or
  recovering ADC and an unavailable wait IRQ. Empty UART reads and writes still return
  zero. Host tests.
- **STATIC.** DMA copies on a non-idle channel return `Busy` before checking the
  deadline. Controller release preserves a late abort and returns `Quarantined`
  on readback. Channel recovery includes all status bits seen during that call
  in the abort report. Host tests.

- **STATIC.** SPI exchanges with an unread native frame return `Busy` before checking
  the deadline, even with a zero timeout. `try_recover` cancels a forgotten transfer
  and returns `Busy` if stop cannot be confirmed. Host tests.

- **STATIC.** Breaking change for callers of the hidden `rp1_rt::status::__state_word`:
  it now requires `unsafe`. Only the safety gate may load and store this word.

- **STATIC.** rp1boot uses the firmware DTB to select the I2C3 pull-up fields for BCM2712
  AON GPIO0/1 (C0/C1 or D0). It no longer writes both registers. If neither compatible is
  present, the loader stops before accessing AON pinctrl.

- **STATIC.** `RingTx::writable_up_to(max)`: free slots capped at `max`, rereading the reader's
  tail only when the cached one shows fewer than `max` free. The link's capped reservations use it.

- **STATIC.** A declaration is refused when a Cargo feature named in `wait_timer` and another
  feature of the package's `[features]` table map to the same build-script variable (for example
  `a-b` and `a_b`). Features that Cargo defines implicitly for optional dependencies are not
  checked.

- **STATIC.** The final DT must have exactly one enabled node named `rp1:link`, `rp1:doorbell`
  and `rp1:header` each (the name read as rp1-linux reads it, trimmed), with the `generic-uio`
  driver and its address and size; Linux could not open the firmware otherwise.

- **STATIC.** rp1boot drops an `rp1,allow-dma-disable` list that an earlier overlay left in
  `/rp1-firmware` before it applies the firmware's overlay, so an empty `dma_disable` list no
  longer inherits it. The generated overlay is unchanged.

- **STATIC.** A legacy `brcm,pins` group that lists one pin twice with two different functions
  is refused; before, only the first function was checked.

- **STATIC.** rp1boot checks the firmware DTB (first its 8-byte header, then its full size) and
  the bundle before reading them: not at address 0, inside the 1 GiB RAM mapping and apart from
  the loader's image and heap. Before, only `end > start` was checked for the bundle, and the
  placement checks ran after the reads. Placements seen so far are far below these limits. Host
  test of the range rule; the loader binary was built, not run.

- **STATIC.** `rp1_linux`: reopening an IRQ-driven Linux -> RP1 overwrite ring compares both
  index words before it skips the recovery kick, so a reader exactly 2^32 messages behind (equal
  low words) still gets woken for the retained data. Host test.

- **STATIC.** `Note::parse` validates RPC records: flags 0 and one non-empty length-prefixed
  name filling the value. A malformed one was accepted and then made every
  `rp1_linux` channel or client open fail with a record error; such a NOTE is now refused when it
  is parsed (`cargo rp1 check`, the loader, Linux). `rp1-build` never wrote one. Host test.

- **STATIC.** `cargo rp1 check` refuses an image with a startup doorbell whose IRQ0 vector does
  not enter the generated `__rp1_p0_IO_BANK0` on proc0 and, when proc1 owns the host vector,
  `__rp1_p1_IO_BANK0` on proc1. The default handler there masks the line and the startup
  notification is lost. Generated images pass unchanged. Host test.

- **STATIC.** `cargo rp1 check` parses the embedded `.rp1.dtbo` as an FDT (header, total size,
  structure block) instead of comparing its magic only, as `docs/build.md` describes; an overlay
  that the loader would reject (e.g. `truncated DTB`) is refused at check time. Host test.

- **STATIC.** `cargo rp1 check` refuses an image whose reset vectors are not the boot stubs:
  proc0's vector 1 (which ELF entry and NOTE `ENTRY` must already equal) must be
  `__rp1_reset0` and proc1's must be `__rp1_reset1`, both in the loaded `.boot` section. Before,
  any decoded function passed, e.g. an ISRAM handler, which a cold boot would enter before
  startup copies ISRAM. Images built by `cargo rp1 build` are unchanged and pass. Host tests.
- **STATIC.** Fix: the default panic handler masks interrupts (PRIMASK) at entry, before it gives
  up the log claim and records the panic; before, a device or SysTick handler of the panicked
  core could run between the record and the park mask. The park itself is unchanged (BASEPRI at
  priority 2, then interrupts on, so SCMI and faults are still served). Custom panic handlers
  are unchanged. NMI and HardFault are not masked. Host test.

- **STATIC.** Fix: `interrupt::Line::disable` ends with DSB and ISB, so no new entry of the
  line's handler starts after `disable` returns (the documented order "disable and unpend the
  separately owned line first" before a driver release now holds on every ARMv7-M core).
  `disable` does not unpend the line and does not stop a handler that is already running,
  including one preempted by the handler that disables its line. Costs two instructions per
  call; the DMA line mask on a stuck channel uses the same sequence.

- **STATIC.** Fix: SPI polling `set_frequency`, `set_mode`, `set_frame_bits` and
  `set_loopback` wait for wire idle under the adaptor's `WaitConfig` timeout, as the blocking
  adaptor does; before, they always waited up to 100 ms. Host test.

- **STATIC.** Fix: admission refusals come before the deadline check, as the wait-mode rules
  say, in four more places: UART polling `read_until` on a resetting UART (`Busy`), I²C
  embedded-hal `transaction` on both adaptors and SPI embedded-hal `flush` with a configured
  timeout that is refused (context, state and address refusals first), and ADC `read_until`
  in both modes on a converting or recovering ADC (`Busy` / `Recovering`). Before, an elapsed
  or refused deadline returned `Timeout` there. Host tests.

- **STATIC.** Fix: an I²C polling transaction on a controller with raw interrupts enabled
  (`custom_i2cN_handler`) restores the interrupt mask only when the controller is ready again
  (success, or a NACK whose stop was confirmed). After a timeout, another fault, or a NACK whose
  stop confirmation timed out (the call still returns the NACK), the mask stays 0, so latched
  status does not reach the application handler before `try_recover`; enable the interrupts
  again after recovery. The return code alone does not tell whether the mask was restored. A
  `Timeout` refused at entry never clears the mask. An NVIC entry already pending stays
  pending. SPI polling already kept the mask on failure. Host test.

- **STATIC.** Fix: I²C target `blocking(..).next_event_until` refuses a disabled managed IRQ line
  with `TargetError::Wait(IrqUnavailable)` before it steps the event stream, as the controller
  adaptor does; before, it could consume a pending event (or answer a read with filler) first.

- **STATIC.** Fix: I²C target `next_event_until` (polling and blocking) reports an event
  that arrived before the deadline instead of `Timeout`; before, an event that raced the deadline
  was left for the next call. A deadline that has elapsed at entry still steps nothing. Host test.

- **STATIC.** Fix: a core that stops, panics or faults inside a UART0 log message no longer
  leaves the other core's main code waiting in its next log call for the rest of the firmware
  epoch. Only entries that never return to the context they run in give the claim up:
  `status::stop`, the new `status::park` (for custom panic handlers), the default panic handler,
  and rp1-rt's fault handlers once they record the fault. Each calls the generated
  `__rp1_log_end` (empty without `[log]`); `stop`, the default panic handler and the fault
  handlers do so before their first terminal record and, with `safety`, before FORCE. An end
  that cannot record (a broken stack, a lockup, the default NMI park) does not. The cut message
  is never finished and later messages of the ended core are dropped; a handler of that core may
  still log after an end that found it idle, and a later end gives that claim up too. The other
  core's first message after the end begins with one best-effort line feed: it ends the cut
  line, or is an empty line, and can also end that core's own unfinished line; it is tried once
  (if it times out, that message returns `fmt::Error` and no separator follows).
  Breaking: `status::record_panic` returns and no longer gives the claim up (a `Display` impl
  could call it and go on writing): a custom panic handler ends in `status::park()` (or `stop`)
  instead of its own wait loop, or the other core may wait for the log forever.
  `status::record_fault` is no longer public, and `__record_stop_before_park` only records (the
  `stop` after it gives the claim up). A new rp1-rt needs the code generated by the matching
  rp1-build (older generated code fails to link with an undefined `__rp1_log_end`); host builds
  of other crates do not need the hook. Host tests, including every interleaving of an end with
  the lock protocol in the lock model; no hardware run.

- **STATIC.** The exclusive-instruction check of `cargo rp1 check` models `it` (writes no
  register), `clz` (writes its destination) and modelled conditional instructions without
  write-back (forget only what their unconditional form writes; before, any of these forgot every
  register). Unmodelled instructions and write-back still forget every register. The check no
  longer assumes that a callee keeps r4–r11 and sp: after every `bl` or `blx`, run or not,
  nothing is known (machine outliner helpers at opt-level "z" write r5 and r6, and a veneer, a
  register call or a wrapper does not show its callee). Both the check of an image and of a
  listing refuse an IT block whose instructions are printed without a condition (`bkpt`, which
  runs whatever the condition, is accepted and not modelled), a `bl` or `blx` whose target is
  not a function entry, and an exclusive-looking mnemonic that is not one of the eight
  exclusives. In an image, a call target inside a loaded section must be a decoded instruction
  at the start of a function symbol with a size, as a vector must (not the middle of a function
  or of an instruction, data, alignment fill, or a local label); the analysis enters it with
  nothing known. A target outside the image is not followed. A listing alone has no symbols:
  there a target must be an instruction with a heading, and one missing from the listing is
  not checked. `dbg` is decoded with its condition. Host tests; no hardware run.

- **STATIC.** Fix: an end of a core while Armed (`status::stop`, panic, fault) forces the
  pins itself, and the monitor's next tick recorded that as `Reason::PinAudit` on the first
  forced pin (EN's CTRL), as if another writer had changed it. While a sampled core state is
  not Running, the pin audit now also accepts a pin's SAFE CTRL word (PAD is unchanged), so
  such a tick records `Reason::Conditions`; the ended core and its state are in that core's
  status word. The record order is unchanged: an unacknowledged latch (`Latch`, including
  `DROPPED`), then clk_sys (`Clock`, no pin read), then progress (`Conditions`, no audit),
  then the first pin mismatch (`PinAudit`), then a sampled core end (`Conditions`). So a CTRL
  that is neither RUN nor SAFE, or a wrong PAD, is `PinAudit` only on a tick that reaches the
  audit; a release aborted by the m4 recheck still records `Latch`. Which tick blocks and
  which pins are forced are unchanged, but in that tick up to 2N − 1 more volatile pin reads
  (N pins with EN; 9 for five) can precede the monitor's `PERMIT` clear, FORCE and Blocked,
  where the audit used to stop at EN's forced CTRL; their time is not measured. The ending
  core's own STATE, DSB, FORCE is unchanged. A one-tick race remains: if the ending core's
  state was read Running just before it ends and forces a CTRL the audit reads later, that
  tick records `PinAudit`, and the Blocked ticks after it do not rewrite the record. Breaking
  for implementors of the unstable `rp1_proto::safety::gate::MonitorIo`: `healthy` takes the
  two core state words the tick read. Host tests. **HW · 2026-12-10**: the `lab/safe-outputs`
  gate (2 diagnostic and 6 counted boots) PASS, and in `lab/servo-observe` the record after an
  owner's `stop` reads `Conditions` while a foreign CTRL write still reads `PinAudit` (20 of 20
  in each of two images).

- **STATIC.** The exclusive-instruction check of `cargo rp1 check` reads a TBB/TBH table
  without a proven index bound from the image's mapping symbols (`$d` after the instruction up
  to the next mapping symbol) and follows each entry with the registers it has, also into
  another function. Before, such a table sent edges with nothing known to every instruction
  the entry width allows and could reject an exclusive in a later function. A table that
  cannot be read this way keeps that fallback. Assumption: the index stays within the table
  as the compiler lays it out (docs/build.md). Host tests; no hardware run.

- **STATIC.** Breaking: rp1-build writes a non-critical NOTE record SAFETY_OUTPUTS (0x27, one
  byte: 1 when the declaration has safety outputs, else 0) into every image; NOTE version stays
  3 and readers that do not know the record skip it. `cargo rp1 check` and `cargo rp1 build`
  reject an image without the record (built by an older rp1-build) and ask for a rebuild, so
  use cargo-rp1 and rp1-build from the same rp1-hal revision. Images with a link embed the
  NOTE's SHA-256 for the startup check, so their loaded constants change (as with any NOTE
  change); images without a link are unchanged outside `.note.rp1`. The record is not the
  design's planned lease record (0x31).

- **STATIC.** `cargo rp1 check` and `cargo rp1 build` (after the final link) fail an image
  whose NOTE declares safety outputs when the resident path of its two SysTick handlers is
  broken: each handler must be the one its SysTick vector installs, have a body and lie wholly
  in the resident ISRAM, and every function they (and `__rp1_safety_end`, when it is a
  function of its own) reach by direct branches, followed by address and through linker
  thunks, must lie wholly in the resident part; a branch target that cannot be read or lies
  in no sized function fails. Not walked: the application's `Safe::service` path and a
  terminal operation (`finish`, panic, fault) with the hook folded in. Policy: safety images are
  built at the release opt-level ("s"); "z" is not supported (observed: a "z" build outlines
  the gate's helpers out of the resident part and is rejected). Host tests, including
  agreement with the lab check on saved release and "z" images; no hardware run.

- **STATIC.** Breaking: `rp1_proto::shm::wake::Waiter::arm_checked` is renamed
  `arm_with_verified_readback`, after the comparison it adds to `arm`. Behaviour is
  unchanged.

- **STATIC.** Fix: on Linux, a `WaitSet` (and so every IRQ `wait`/`recv`, the fallback IRQ
  RPC and IRQ channel receive) and the startup wait cancelled their tickets after a result
  that had already found the link down: a serving core's status block read as all ones
  passed the session check that guards the cancel, so `RX_WAIT` or the mailbox `WAIT` was
  written and read back after the disconnect was known. A wait that ends in
  `PeerDown(LinkDown)`, `PeerDown(Restarted)` or `PeerDown(Supervisor)` now releases the
  listener without touching its tickets, the same rule as the direct RPC; the next open
  retires the arms. Host tests; not produced on hardware.

- **STATIC.** Fix: the lab fixture `IrqEvents::count_until` reported a poll that returned
  `POLLERR`, `POLLHUP` or `POLLNVAL` without `POLLIN` as a quiet vector
  (`ready_at_deadline: false`). It now returns an error. Host test.

- **STATIC.** Fix: on Linux, a `WaitSet` whose deadline passed while it armed its tickets
  took the scan after arming as an ordinary one: data published meanwhile came back `Ready`
  without the final scan's count intake, spent-ticket check and `NotifyLost`, and an empty
  scan returned `Armed` after the deadline. A scan after arming that starts at or after the
  deadline is now the final scan, as in `dispatch` (`Timeout`, `NotifyLost`, or `Ready` with a
  count; an RPC wait returns the reply). This costs one clock read per scan after arming.
  Host test; not produced on hardware.

- **STATIC.** Fix: on Linux, an IRQ RPC `call` without `RPC_REPLY_WAKE` published the request
  and rang RP1 before it found that another wait (an external `WaitSet`) held the session's
  listener, and then returned `Busy`: RP1 ran a request reported as not sent, and a retry ran
  it twice. Both IRQ paths now claim the listener before publishing, so a live call returns
  `Busy` and sends nothing; an expired call still returns `Timeout` first. Host test; not
  produced on hardware.

- **STATIC.** Fix: on Linux, a direct IRQ RPC `call` that found the link down or RP1
  restarted while its reply ticket was armed still cancelled the ticket, writing and reading
  back BAR2 after the disconnect was known. A call that ends in `PeerDown(LinkDown)`,
  `PeerDown(Restarted)` or `PeerDown(Supervisor)` now leaves the ticket alone (the next open
  retires the arm), and a call that ends in another error checks the window before it cancels;
  it still returns its own error. A reply or a timeout cancels as before. Host tests; not
  produced on hardware.

- **STATIC.** ISRAM: a plain drain of an IRQ ring (`RingRx::drain`, `Channel::respond`,
  `Channel::drain`) no longer places a copy of the direct-request drain in ISRAM for each
  handler. Of the generated endpoints only an RPC request ring is attached direct, and its
  `Server` drains it in ISRAM, so that path never runs for a plain drain of a generated
  endpoint; its copy now sits with the cold code in shared SRAM and keeps the same behaviour
  (host test). A ring attached direct by hand (`generated::irq_ring_rx`) and drained as a plain
  ring runs that loop in shared SRAM. The wake rows (`ping-wake`, `ping-control`, `ping-wait-api`) take about 780 B less
  ISRAM, `ping-baseline-irq` and `dual-core` about 350 B and 300 B. The ISRAM drain and serving
  loops keep their instructions; only the call on the unreachable direct branch changes target.

- **STATIC.** Fix: an overwrite ring's reader that read `head_hi` before the writer wrapped
  `head` past `2^32` and `head` after both of the writer's stores built a 64-bit `head` a lap
  too small. A reader a full lap behind could then return a message of the next lap as an
  old index, and later return it again at its real index. The reader (RP1's
  `rp1_proto::shm::RingRx` and Linux's `RingRx`) now reads `head_hi` again after `head` and
  samples once more if it changed. A sample whose low-word read sees the wrapped `head` while
  its second `head_hi` read still precedes the writer's `head_hi` store is still undetectable
  without a wire change; a reader a full lap behind can then still deliver a message twice
  (protocol.md §2.3). Host test over every interleaving of two pushes across the wrap with
  every load of one `pop`, retries included, from logical tail 0; not produced on hardware.

- **STATIC; HW · 2026-12-09 for the gates, the round trip and the Linux re-arm; HW · 2026-12-10
  for RP1's `RingRx::wait` re-arm.** Fix: an IRQ
  receive wait could sleep to its deadline with data waiting. A publication whose data the waiter did not see (RP1's `send_slice(&[])` or `flush()` on an
  empty ring, or an overwrite `head` read mid-wrap) spent the waiter's ticket, and the next
  publication sent no pulse. Linux's `WaitSet` (and so every IRQ `wait`/`recv`) and RP1's
  `RingRx::wait` / `RingTx::wait_writable` now arm a fresh ticket when an endpoint looks empty
  under a spent one, and look again. Host tests reproduce it on both sides. Only a scan after
  a new wake (an IRQ count on Linux, a doorbell event on RP1) or the final scan at the deadline
  looks at the ticket when it finds the endpoint empty, so a wait that arms, sleeps and wakes
  to data does no extra access (host tests pin the ticket operations and the link-page reads).
  If the notification of a ticket spent without visible data is lost, the waiter learns at its
  deadline (the final scan, or `NotifyLost`), not earlier.
  RP1's `RingTx::flush()` no longer publishes a ticket or pulses when the reader has taken
  every message (on an overwrite ring both index words must match, so a reader a full index
  lap behind is still woken). `send_slice(&[])` now acts as `flush`: it still wakes a reader
  with a message left, which also retries a pulse that failed earlier.
  With this fix and the two below, the hardware gates (wake, GPIO link, baselines, ping, SHM)
  pass unchanged, and the link IRQ round trip of the baseline-irq and wake rows shows no shift
  from main (HW · 2026-12-09). The Linux-side re-arm was observed on hardware with an empty
  wake forced by a lab hook (`lab/ticket-rearm`, HW · 2026-12-09): the fixed reader returned in
  about 20 ms in 100 of 100 rounds, and the reader before the fix slept to its 1 s deadline in
  100 of 100. RP1's `RingRx::wait` re-arm was observed on hardware with a receive ticket spent
  by a Linux lab hook (`lab/unobserved-hw` scenario 1, HW · 2026-12-10): the fixed wait woke on
  the real publication in 100 of 100 rounds, about 21 ms after it started, and the wait before
  the fix slept to its 1 s deadline with `NotifyLost` in 100 of 100. A spent ticket produced by
  product code (including the overwrite `head` read mid-wrap) and RP1's `RingTx::wait_writable`
  re-arm were not produced on hardware and rest on the host tests.

- **STATIC.** Fix: RP1's IRQ `send`, `send_slice` and `flush` returned success when the
  notification step found the session gone (PERSTn took the window after the entry check).
  They now return `LinkLost`, as the ring module documents. For `send` and `send_slice` the
  error comes after the push: the message or batch may already be published and seen by the
  reader, so delivery is unknown. A serving loop's reply (`Server::serve`,
  `Channel::respond`) that finds the session gone at its wake ends the batch: nothing is
  pulsed, the reply's delivery is unknown (its stores may have gone to the lost window), no
  further request is taken, and the call returns `LinkLost`.
  `Server` now panics on an overwrite reply ring (an `rpc` declaration has none), which lets
  its reply wake read only the low `tail` word. A lost session and an overwrite reply ring
  were not produced on hardware: `LinkLost`, the batch stop and the panic rest on host tests.

- **STATIC.** Fix: RP1's `Server::serve` returned `Idle` when the reply wake that a direct
  request asked for found the session gone, so a loop could sleep without seeing the loss,
  and a pulse that had failed earlier was still retried. It now returns `LinkLost` and pulses
  nothing (host test; not produced on hardware).

- **STATIC; HW · 2026-12-10 for both re-arms.** Fix: RP1's `wait_any` kept a reply credit
  ticket that Linux had spent on a credit for space RP1 had not seen (the reply ring filled
  again first). Linux's next credit then sent no doorbell, so the wait slept to its final scan and returned `NotifyLost` with space free.
  Like the receive ticket, an armed credit ticket found spent is now re-armed and the service
  looked at again. Both checks also run on `wait_any`'s first probe, not only after a new
  doorbell event or at the deadline: a drain that took the data before the wait may have left
  a ticket spent whose doorbell was counted already. Host test reproduces the credit case.
  Both re-arms were observed on hardware with the ticket spent by a Linux lab hook
  (`lab/unobserved-hw` scenarios 2 and 3, HW · 2026-12-10): the fixed `wait_any` woke on the real
  publication in 100 of 100 rounds each, about 21 and 22 ms after it started, and the wait
  before each fix slept to its 1 s deadline with `NotifyLost` in 100 of 100. A spend from
  product code (scenario 3's late credit within one Linux pop) was not produced on hardware.

- **STATIC.** Behavior change in the generated `open` / `open_until`: an IRQ receive
  endpoint's first arm already failed the open when its session check found the window lost;
  it now also checks the arm's readback, and a mismatch fails the open before the next
  endpoint attaches (before, it was ignored). That loss, and any other `LinkLost` an endpoint
  sees while attaching, is returned as `OpenError::LinkLost` (for `open` and `open_until`,
  inside `OpenUntilError::Open`), as from the open's own status checks; `OpenError::Attach`
  no longer carries `LinkLost`. Host tests.

- **STATIC.** Fix: on Linux, an IRQ send or credit publication whose BAR2 sequence readback
  came back all ones returned `PeerDown(Restarted)`. A failed publisher check or readback is
  now classified by a following `SHM_STATUS` sample: all ones or `SHM_WINDOW_LOST` gives
  `PeerDown(LinkDown)`, anything else `PeerDown(Restarted)`, so a readable status after an
  all-ones readback still reports `Restarted`. Host test.

- **STATIC.** Fix: on Linux, a direct IRQ RPC `call` whose deadline had already passed
  returned `Busy` while another wait held the session's listener. It now returns `Timeout`
  first, sending nothing; protocol.md no longer says that a zero-timeout `call` forces the
  doorbell (use `post`).

- **STATIC.** `cargo rp1 check`'s hot exits had false negatives; they are closed, and the
  check counts four kinds ([rules](build.md#hot-exit-の検査)).
  - A handler call is hot when it dominates every return of the handler. Paths that end
    abnormally (a panic, a trap, a loop without an exit) no longer hide it: before, one bounds
    check before the call, or an ISRAM helper that could panic, kept it from being counted. A
    handler that cannot return is judged by where it stops (traps and calls that cannot return,
    conditional ones included, and the heads of park loops).
  - A conditional tail call (`bxne r3`, a conditional branch to a veneer) that is a handler's
    only return is hot.
  - Indirect calls in hot positions are a limit of their own (`hot_indirect`,
    `--hot-indirect`), not only a printed count.
  - Candidates (`hot_candidates`, `--hot-candidates`): a call on every iteration through a
    loop's back edge, when the loop's other back edges are taken before the call or end a
    retry arm that only waits (wait for a flag, then call, with the wait sharing the loop
    head). The graph cannot tell such a wait from a counter, so they are counted apart from
    hot exits; the same loop with its own wait head was already a hot exit.
  - Vector handlers outside ISRAM are listed and counted (`handlers_outside_isram`,
    `--handlers-outside-isram`), whether they return or not, except those in the declared
    shared-SRAM region (`#[interrupt(.., sram)]`, `#[resident]`, `#[cold]`: the PERSTn
    detector, proc0's SCMI server, the unhandled-IRQ handler) and park handlers (frame setup
    and a wait loop only, as rp1-rt's `__rp1_default`), which are listed as not counted.
  - Recursion through an ISRAM function, conditional or through shared-SRAM functions, is
    refused like tail-call cycles were; only calls the entries can reach count.
  - The check covers calls only, not loads and stores to shared SRAM.

  **Breaking:** giving any of the four limits (`hot_exits` in a budget row, `--hot-exits` on
  the command line) holds the kinds without a limit at 0, so a row with only `hot_exits = 0`
  now also requires no hot indirect call, no call after a wait and no counted handler outside
  ISRAM. `Require::hot_exits` became `Require::hot` and `Budget::hot_exits` became
  `Budget::hot` (`hot_exits::Limits`). Across the CI firmware rows (STATIC, 2026-12-09) no row
  changes its result and none needs a new limit.

- **STATIC.** Fix: an overwrite ring's reader could return a payload that mixed two messages.
  After the copy it read the slot's `seq` and then its length word. A writer that lapped the
  reader during the copy could store its new `seq` and the plain length between those two loads,
  so the old `seq` and the new length matched the first sample. The reader now reads the length
  word, then `seq`, with a barrier between: the writer stores `seq` before it clears `BUSY`, so a
  copy that saw new payload sees `BUSY` or the new `seq` (`Lost(1)`). A host test runs every
  interleaving of the writer's stores with one `pop`, for 32- and 64-bit copies on either side.
  Overwrite rings are read on Linux (`rp1_linux::RingRx`), so Linux clients that read them must
  be rebuilt. The hardware gates pass unchanged with the fix (HW · 2026-12-09). `lab/ring-lap`
  read an overwrite ring while its writer lapped the reader and got no torn message
  (HW · 2026-12-09), but the reader before the fix did not tear there either, so the fix still
  rests on the host test.

- **STATIC.** Fix: rp1-linux's mapped word accessors checked `offset + 4 <= len`, which wraps
  for the largest aligned offsets in a release build and let them reach the pointer arithmetic.
  They now check `offset <= len - 4`; only that assertion changed.

- **HW · 2026-12-09.** New lab clients and verifiers for three images that had no hardware
  verdict. `lab/ping-client` gains `servo-samples` (reads servo-skeleton's `samples` ring and
  prints one summary line, with a per-sample duty/position check) and `link-wake-probe`
  (commands the link-wake delivery fixture and attributes each `rp1:irq` interrupt to one
  command, with stale-activity, in-flight and firmware completion checks). Both use the new
  `rp1_linux::fixture` module (link words, a core's doorbell force, the `rp1:irq` count), behind
  `test-hooks`. The link-wake fixture now writes a completion word at link + 0x34.
  `lab/servo-skeleton/verify.py`, `lab/link-wake/verify.py` and
  `lab/ping-firmware/ping-custom-link/verify.py` judge a cold boot and match the booted bundle ID
  against the deployed set's. One cold boot per image at `d259ae5` passed all three
  ([lab index](../lab/README.md#index)), including proc1's stop pulse on the link-wake fixture.

- **STATIC.** The session check of the link's waiters and publishers
  (`rp1_proto::shm::wake::{Waiter, Publisher}`) is a direct call. rp1-link passed
  `generated::wake_session` as a `fn` pointer, which `cargo rp1 build`'s automatic ISRAM
  placement cannot follow, so the check ran from ISRAM only in images where an ISRAM function
  also called it directly (dual-core, servo-skeleton and the ping images that use the link), and
  from shared SRAM on every arm, pending, cancel, publish and credit step in the others. It now
  passes a zero-sized type, and the placement puts `wake_session` in ISRAM wherever ISRAM code
  reaches it. Across the CI firmware rows it moved from shared SRAM to ISRAM in the eight images
  where it was only called through the pointer (pm-instrument and the seven shm-firmware rows,
  64 to 68 bytes of ISRAM each), was already in ISRAM in fourteen (dual-core, the three
  servo-skeleton rows and eleven ping rows), and stays in shared SRAM in the two irq-proof rows,
  where no ISRAM code calls it; the other rows do not contain it. `Waiter` and `Publisher` take
  any `rp1_proto::shm::wake::Live<S>`; every `Fn() -> Result<S, SessionError>` is one, so
  existing callers compile unchanged.

- **STATIC.** `cargo rp1 check` reports hot exits: calls that leave ISRAM on every completed
  iteration of a loop in an ISRAM function (the call dominates every latch of the loop), or on
  every entry of a vector handler in ISRAM, assuming a loop with an exit takes it (no end of
  the handler and no loop that cannot finish is reachable without it; a status poll that never
  sees its bit would skip the call at run time), directly, as a tail call or through a
  long-branch thunk,
  including the calls an ISRAM callee makes every time. It prints their count and one line per
  hot exit (ISRAM function -> callee, call site, loop head or handler), and counts indirect
  calls in those positions separately, without a bound. A `hot_exits` key in a `budgets.toml`
  row is a limit: a higher count fails (unlike `resident_calls`, which only warns); a row
  without the key is not gated. `--hot-exits <n>` sets the limit on the command line
  ([rules](build.md#hot-exit-の検査)). The
  analysis refuses rather than guesses: an ISRAM function whose control flow it cannot decode
  (including a switch table without a proven bound or a recorded extent, a call or vector into
  ISRAM that is not a function's start, also from shared-SRAM code, tail calls that form a
  cycle, and recursion through calls that run every time) is an error that names it. It is a
  lint against accidental calls to shared SRAM on hot paths, not a proof: a switch table
  without a proven index bound is read from its data mapping extent, and padding inside that
  extent that decodes as an entry can add a path. The product rows of `budgets.toml` record `hot_exits = 0`, and CI passes
  `--hot-exits 0` for every firmware row except the safe-outputs lab rows, whose SysTick
  handlers call their `#[resident]` probe on every tick (2). It finds both earlier regressions
  of this kind, the terminal relay and the ping baseline probe, in their images before the
  fixes. `lab/check-terminal-relay.py` still checks the relay's loops in CI: the loop must
  not call the named hot relay code (`status::terminal`, `observed_epochs`, `pulse_terminals`,
  `TerminalRelay::relay`, `Probe::report`) outside ISRAM, and for each branch that guards
  `pulse_new_terminals`, some path from the epoch-equal edge must reach the loop again or a
  `wfe` without a call out of ISRAM. It does not reject a call out of ISRAM on another path.

- **STATIC.** Fix: the link IRQ round trip regressed when the terminal relay moved out of
  ISRAM. HW 2026-12-08, ping-baseline-irq: p50/p99 12.83/13.28 µs with this change, 15.44/16.28 µs
  before it; the slow image alternated sample by sample between two modes, 12.85 and 15.96 µs.
  The dual-core example's `PING_RTT` p99 went from 16 µs to 13 µs in every boot.
  `VectorOwner::pulse_terminals`, `TerminalRelay::relay` and their status read are now always
  inlined, so while nothing new was published, which is every ordinary iteration, the
  check runs where its caller runs: in ISRAM in an `#[isram]` service loop, with or without
  `cargo rp1 build`'s automatic placement. A new terminal goes through the cold
  `pulse_new_terminals`, which publishes the ticket and calls the ISRAM pulse routine; failure
  counting is cold too. The API and the relay semantics are unchanged.
  `lab/check-terminal-relay.py` checks the loop's ELF in CI.

- **STATIC.** `rp1_link::notify::TerminalRelay` wraps the generated `host_irq` resource
  (`VectorOwner`). Its `relay(first_failure)` relays the cores' terminal states like
  `VectorOwner::pulse_terminals`, counts failures (`failures()`) and calls `first_failure` only
  on the first one. It replaces the hand-written `pulse_error_logged` flag and cold helper in
  the vector owner's service loop:

  ```rust
  let mut terminals = TerminalRelay::new(host_irq);
  loop {
      // ...
      terminals.relay(|error| {
          let _ = log!("terminal IRQ failed: {error:?}\n");
      });
  }
  ```

  `owner_mut()` reaches the wrapped owner for loops that also call `ready()` or `pulse()`.
  `VectorOwner` and its methods are now in the API documentation (its layout is unchanged; only
  the generated-only `__new` stays hidden). The lab library's `ping_firmware::relay_terminals`
  is removed; its images use `TerminalRelay`.

- **Breaking. STATIC.** The ping and PIO DMA lab images are selected by package or binary
  instead of Cargo features. Each ping image is its own package in `lab/ping-firmware/<image>/`
  over the `ping-firmware` library, with its declaration in its own manifest and a NOTE named
  after the package; the PIO DMA images are binaries of `pio-dma-parity`. The ELF takes the
  package or binary name. `RP1_GPIO_LINK_PRIORITY` still selects the GPIO link priority.

  | Before (`cargo rp1 build ...`, ELF) | After (`cargo rp1 build ...`, ELF) |
  |---|---|
  | `-p ping-firmware`, `ping-firmware` | `-p ping-startup-probes`, `ping-startup-probes` |
  | `-p ping-firmware --features ping-test`, `ping-firmware` | `-p ping-wake`, `ping-wake` |
  | `-p ping-firmware --features link-wake`, `ping-firmware` | `-p ping-wake`, `ping-wake` |
  | `-p ping-firmware --features ping-control`, `ping-firmware` | `-p ping-control`, `ping-control` |
  | `-p ping-firmware --features ping-control-local`, `ping-firmware` | `-p ping-control-local`, `ping-control-local` |
  | `-p ping-firmware --features ping-wait-api`, `ping-firmware` | `-p ping-wait-api`, `ping-wait-api` |
  | `-p ping-firmware --features gpio-link-test`, `ping-firmware` | `-p ping-gpio-link`, `ping-gpio-link` |
  | `-p ping-firmware --features custom-link-test`, `ping-firmware` | `-p ping-custom-link`, `ping-custom-link` |
  | `-p ping-firmware --features ping-poll`, `ping-firmware` | `-p ping-poll`, `ping-poll` |
  | `-p ping-firmware --features baseline-irq`, `ping-firmware` | `-p ping-baseline-irq`, `ping-baseline-irq` |
  | `-p ping-firmware --features baseline-poll`, `ping-firmware` | `-p ping-baseline-poll`, `ping-baseline-poll` |
  | `-p pio-dma-parity`, `pio-dma-parity` | `-p pio-dma-parity --bin transfer`, `transfer` |
  | `-p pio-dma-parity --features quarantine`, `pio-dma-parity` | `-p pio-dma-parity --bin quarantine`, `quarantine` |
  | `-p pio-dma-parity --features tx-probe`, `pio-dma-parity` | `-p pio-dma-parity --bin tx-probe`, `tx-probe` |
  | `-p pio-dma-parity --features tx-campaign`, `pio-dma-parity` | `-p pio-dma-parity --bin tx-campaign`, `tx-campaign` |
  | `-p pio-dma-parity --features tx-matrix`, `pio-dma-parity` | `-p pio-dma-parity --bin tx-matrix`, `tx-matrix` |

- **Breaking. STATIC.** The overlay no longer adds `/openamp-address-space { status =
  "disabled"; }`; on the stock board DT the fragment only created an empty disabled node. Every
  image's overlay changes by that fragment. Only the old PoC base DT has that node, enabled:
  the final-DTB check (`cargo rp1 check --dtb`, `RP1_BOARD_DTB` and rp1boot) now refuses an
  enabled `/openamp-address-space` instead of disabling it.

- **Breaking. STATIC.** The generated `rp1::platform::__prepare_before_link` is gone, so the
  generated code has no lab variant and no `test-hooks` cfg (rp1-build no longer declares that
  cfg for the firmware crate). A lab image calls rp1-hal's hook on its token:
  `p.platform.__prepare_before_link(core, rp1::log::init, before_link)` (rp1-hal `test-hooks`).

- **Breaking. STATIC.** `rp1_hal::dma::Irq::__on_interrupt()` returns `()`. The fired bitmap
  (payload channels in the low byte, request ACK channels in the high byte) is
  `Irq::__on_interrupt_observed() -> u16`, behind `test-hooks`, for the lab's IRQ40 observer;
  only with it (and in host tests) does the dispatcher keep each channel's block phase.

- **Breaking. STATIC.** The safety monitor's lab instrumentation left rp1-hal. The tick and
  release counters, the stall injector and the SysTick stamps of `rp1_hal::safety::lab` are in
  `lab/safe-outputs`, which routes its generated SysTick handlers and starts through them.
  rp1-hal keeps one doc-hidden seam behind `test-hooks`, and without it the monitor's gate
  accesses carry no hooks. Products are unchanged.

  | Before | After |
  |---|---|
  | `rp1_hal::safety::lab::{STATS, Stats, Ticks, Releases, stamp, elapsed, stamp_pair_cost, last_tick}` | lab/safe-outputs `probe` module |
  | monitor ticks counted through cfg'd calls in `__monitor_tick` / `__backstop_tick` / `start_systick` | `rp1_hal::safety::probe::monitor_tick(table, &mut impl Probe)`; the lab wraps `__backstop_tick`, `__start_monitor`, `__start_backstop` |
  | `rp1_hal::safety::lab::force` | `rp1_hal::safety::probe::force` |
  | `rp1_hal::safety::lab::last_trip` | `Safe::last_trip` / `Reporter::last_trip` |
  | — | `rp1_hal::safety::probe::{Probe, period_us, enable, now_us}` |

- **Breaking. STATIC.** The rest of the declaration values are typed the same way: the
  alarms, the `[safety]` keywords, `stack` and `link_page`. Each serializes to the string it
  was read from, so the declaration hash, the note and the images are unchanged. A value
  outside the allowed set is refused when the declaration is read, with the value and the
  allowed ones in the message (``unknown variant `ALARM9`, expected one of `ALARM0`,
  `ALARM1`, `ALARM2`, `ALARM3` ``); before, an unknown alarm failed later as an unknown
  peripheral, and a bad `[safety]` keyword or stack size at validation. `link_page` other than
  `"16KiB"` is refused when read instead of by `validate`. Values are strings only. A stack
  size is digits, optionally followed by `KiB`: a leading `+` (`"+4096"`, `"+4KiB"`), which
  the integer parser used to accept, is now refused; write `"4096"` or `"4KiB"`. Block
  ownership ids come from the board instance table instead of the name's prefix; the ids are
  unchanged.

  | Before | After |
  |---|---|
  | `metadata::Core::timer: Vec<String>`, `wait_timer: Option<String>` | `Vec<Alarm>`, `Option<Alarm>` (`Alarm::{from_name, number, as_str, hal_type}`) |
  | `metadata::Periodic::Alarm(String)` | `Periodic::Alarm(Alarm)`; `Core::periodic_alarm() -> Option<Alarm>` |
  | `metadata::Stack::{proc0, proc1}: String` | `StackSize` (`parse`, `bytes`, `as_str`); digits or digits + `KiB`, no leading `+` |
  | `metadata::Declaration::link_page: String` | `LinkPage` (`Kib16` only) |
  | `safety::Safety::{monitor, owner}: String` | `CoreId` |
  | `safety::SafetyPin::{kind, safe}: String`, `drive`, `slew`, `pull`: `Option<String>` | `PinKind`, `SafeLevel`, `Option<Drive>`, `Option<Slew>`, `Option<Pull>` |

- **Breaking. STATIC.** The build tools read declaration values into types. In rp1-build's
  `metadata`, the `[[shm]]` fields, `services.scmi.core` and `clock.authority` are enums that
  serialize to the same strings, so the declaration hash, the note and the images are
  unchanged. A value outside the allowed set, and `clock.authority = "linux"`, are refused
  when the declaration is read, with the allowed values in the message. The values are
  strings only: a table such as `core = { proc0 = {} }` is refused.

  | Before | After |
  |---|---|
  | `metadata::Shm::kind: String`, `core: String` | `kind: EndpointKind`, `core: CoreId` |
  | `metadata::Shm::direction`, `overflow`, `placement`, `writer`, `linux_map`: `Option<String>` | `Option<Direction>`, `Option<Overflow>`, `Option<Placement>`, `Option<BlockWriter>`, `Option<LinuxMap>` |
  | `metadata::Shm::notify: Option<Directional<String>>` | `Option<Directional<Notify>>` |
  | `metadata::Scmi::core: Option<String>` | `Option<CoreId>` |
  | `metadata::Clock::authority: String` | `ClockAuthority` (`Rp1` only) |
  | `cargo_rp1::isram::{ISRAM_START, ISRAM_SIZE}` | `cargo_rp1::memory::{ISRAM, ISRAM_BYTES}` (also `DSRAM`, `IMAGE`, `within`) |
  | — | `rp1_proto::note::ShmRegion::{encoded_len, encode}` (the inverse of `parse`) |

- **Breaking. STATIC.** rp1-linux reports an unreachable RP1 one way, and names a missing
  endpoint. A PCIe link that is down reads the same with or without a session and has the
  same remedy, so it is always `PeerDown(PeerDown::LinkDown)`. Firmware is unchanged.

  | Before | After |
  |---|---|
  | `rp1_linux::Error::LinkDown` (BAR2 reads all ones: `Firmware::open`, `Monitor::status`, startup) | `Error::PeerDown(PeerDown::LinkDown)`, as from an attached session |
  | `Error::Unknown` (no endpoint under that name: no such ring or block, a `-` half, a channel/RPC name of the other kind, a channel without rings) | `Error::NoSuchEndpoint`; an existing ring or block of another kind, direction or type stays `Error::WrongEndpoint` |
  | `Error::Unknown` from `Monitor::open` / `Firmware::open` or a doorbell lookup when the note has no LINK record | `Error::Note(note::Error::Missing { kind: LINK })` |

- **Breaking. STATIC.** `rp1_proto::Error` is split by what failed. Ring, block and
  newest-value calls return `rp1_proto::shm::Error` (re-exported as `rp1_link::Error`), whose
  variants each have one cause and one remedy; `Header::open` returns `shm::HeaderError`; the
  note parser returns `note::Error`, which names the record kind or byte offset that failed;
  the bundle parser and `find_token` return `bundle::Error`. `Display` of each is a sentence.
  The wire format and every register and memory access are unchanged.

  | Before | After |
  |---|---|
  | `rp1_proto::Error` | `rp1_proto::shm::Error` (rings, blocks, latest); `shm::HeaderError`; `note::Error`; `bundle::Error` |
  | `Full`, `Lost(n)` | unchanged (`shm::Error`) |
  | `Corrupt`; `Invalid` for a slot length that is not the type's | `shm::Error::Corrupt` for both |
  | `Invalid` from `RingTx`/`RingRx`/`Block`/`LatestTx`/`LatestRx::attach` | `shm::Error::Layout` |
  | `Invalid` from `push_request`, `pop_request`, `newest` on an overwrite ring | `shm::Error::WrongMode` |
  | `Invalid` from `BlockWriter::write_words`/`fill`, `BlockReader::read_word`/`read_words` | `shm::Error::OutOfBounds` |
  | `NotReady` from `Block::read`/`read_with` | `shm::Error::Retry` |
  | `Reset` from rp1-link endpoints (window lost or session no longer valid), `LatestTx`/`LatestRx::attach` | `shm::Error::LinkLost` |
  | `Reset` from `Server::serve` after a failed reply | `shm::Error::ReplyFailed` (the failing call itself returns its cause) |
  | `WaitError::Link(Reset)` from a wait whose scan reaches a server after a failed reply | `WaitError::Link(ReplyFailed)`; timer errors and earlier endpoints' errors still come first |
  | `Header::open` → `Invalid` (misaligned) | `HeaderError::Misaligned` |
  | `Header::open` → `NotReady` | `HeaderError::NotPublished` (zero or odd generation) or `Incompatible` (magic, size, version) |
  | `Header::open` → `Mismatch` | `HeaderError::OtherFirmware` (digest), `Capabilities` (accepted caps) or `OtherSession` (generation, epoch) |
  | note `Invalid` | `note::Error::Envelope`, `Header`, `Framing { offset }`, `Record { kind }`, `Duplicate { kind }`, `WakeAbi { found }` (LINK_WAKE ABI), `Missing { kind: LINK_WAKE }` (regions without LINK_WAKE), `Conflict { kind, with }` (area or region against the mailbox or area), `Overlap { first, second }`, `SameName { first, second }` |
  | note `Mismatch` | `note::Error::UnknownCritical { kind }`, `Record { kind }` (inside one record), `Missing { kind: LINK_WAKE }` (a LINK host vector without LINK_WAKE) or `Conflict { kind, with }` |
  | note `Missing(u32)` | `note::Error::Missing { kind: u16 }` |
  | note `Unsupported` | `note::Error::OtherType { found }` (envelope type) or `OtherVersion { found }` (descriptor version) |
  | `note::u16_at`, `u32_at` → `Result<_, Error>`; `ShmRegion::storage` → `Result` | `Option` |
  | bundle `Invalid` | `bundle::Error::NotBundle`, `Truncated` (magic, short header), `Unsupported`, `Header`, `Entry { index }`, `Missing { kind }`; `find_token`: `NoToken` |
  | `find_token` `Mismatch` | `bundle::Error::RepeatedToken` |
  | `rp1_link::OpenError::Reset` | `OpenError::LinkLost` |
  | `OpenError::Attach(Invalid)` for an unknown `SHM_STATUS` | `OpenError::UnknownStatus(status)` |
  | `rp1_linux::Error::Proto(e)` | `Error::Shm(e)` for ring and block calls, `Error::Note(e)` for the boot DT's note |
  | `Proto(NotReady)` before `wait_ready` | `Error::NoSession` |
  | `Proto(NotReady)` from `Monitor::status` | `Error::NoStatus` |
  | `Proto(Reset)` from `Monitor::health` | `Error::PeerDown(PeerDown::Restarted)` |
  | `Proto(Mismatch)` for an endpoint of another type or kind | `Error::WrongEndpoint` |
  | `Proto(Mismatch)` for channel or RPC rings that do not pair | `Error::InvalidPair { name, reason: PairFault }` |
  | `Proto(Mismatch)` for a malformed RPC record | `Error::Note(note::Error::Record { kind: RPC })` |
  | `Proto(Invalid)` from `Block::write`, `begin_write`, `reclaim` on a `writer = "rp1"` block | `Error::ReadOnly` |
  | `Proto(Invalid)` from `Block::write` on a `writer = "both"` block | `Error::SharedBlock` |
  | `Proto(Mismatch)` for a startup status outside the protocol | `Error::Protocol(Protocol::Status { status })` |
  | Startup sequence or request-specific acceptance mismatch | Removed with the sequence words. Ready is checked by capability subset |
  | Accepted capabilities missing a required bit | `Error::Unsupported` |
  | Accepted capabilities outside the known offer | `Error::Protocol(Protocol::InvalidAcceptance { accepted, offered })` |
  | `Proto(e)` from `Header::open` | `Error::Header(e)` (see the `HeaderError` rows); another generation or boot: `PeerDown(Restarted)` |
  | `Proto(Mismatch)` for a region count other than the note's | `Error::RegionCount { header, note }` |
  | `Proto(Mismatch)` for an IRQ or credit ring whose core has no LINK doorbell | `Error::Note(note::Error::Conflict { kind: SHM_REGION, with: LINK })`, refused when the note is parsed |

- **Breaking. STATIC.** rp1-hal waits follow one convention. A non-blocking readiness step is
  `try_*` returning `Result<Try<T>, E>`. IRQ waits go through `x.blocking(&mut wait_timer)`
  and explicit polling through `x.polling()`, both with methods `*_until(end)` that take an
  absolute `Deadline`. By-value teardowns (`free_until`, `free_polling`,
  `free_polling_until`) keep their names and arguments. Errors keep a plain `Timeout` and
  carry every other timer refusal as `Wait(timer::Error)`. `Deadline::after(Duration::ZERO)`
  is now `Ok`: a deadline that has already elapsed. Work not yet started refuses it with
  `Timeout` before touching the device; running DMA work makes a final check
  ([wait modes](wait-modes.md#explicit-polling) lists the per-operation entry rules and the
  calls that keep their own result shapes). Older entries below show the spellings of their
  own release; this table supersedes them.

  | Before | After |
  |---|---|
  | UART `try_write_byte`, `try_flush` → `Result<bool, _>`; `try_read_byte` → `Result<Option<u8>, _>` | `Result<Try<()>, _>`, `Result<Try<u8>, _>` |
  | UART `write_polling(bytes, end)`, `read_polling(bytes, end)`, `flush_polling(end)` | `uart.polling().write_until` / `read_until` / `flush_until` |
  | `uart::Error::{InvalidDeadline, WrongContext, Masked, IrqUnavailable, AlarmUnavailable}` | `uart::Error::Wait(timer::Error)` |
  | `Adc::try_sample()` → `Result<Option<u16>, _>` | `Result<Try<u16>, _>` |
  | `Adc::read_polling(ch)`, `read_polling_until(ch, end)`, `read_temperature_polling()` | `adc.polling().read_until(ch, end)`, `adc.polling().read_temperature_until(end)` |
  | `adc::Error::{InvalidDeadline, WrongContext, Masked, IrqUnavailable, AlarmUnavailable}` | `adc::Error::Wait(timer::Error)` |
  | SPI `transfer_polling(r, w, end)`, `flush_polling(end)` | `spi.polling().transfer_until(r, w, end)`, `flush_until(end)` |
  | `spi::Error::{InvalidDeadline, WrongContext, IrqUnavailable, AlarmUnavailable}` (a masked call reported as `WrongContext`) | `spi::Error::Wait(timer::Error)`; a masked call is now `Wait(Masked)`, distinct from `Wait(WrongContext)` |
  | I²C `transaction_polling(addr, ops)`, `transaction_polling_until(addr, ops, end)` | `i2c.polling().transaction_until(addr, ops, end)` (or the `polling()` embedded-hal impl) |
  | `i2c::Error::{InvalidDeadline, WrongContext, IrqUnavailable, AlarmUnavailable}` (a masked call reported as `WrongContext`) | `i2c::Error::Wait(timer::Error)`; a masked call is now `Wait(Masked)`, distinct from `Wait(WrongContext)` |
  | I²C target `try_next_event()` → `Result<Option<Event>, _>` | `Result<Try<Event>, _>` |
  | I²C target `next_event_until(&mut timer, end)`, `next_event_polling_until(end)` | `target.blocking(&mut timer).next_event_until(end)`, `target.polling().next_event_until(end)` |
  | `TargetError::Bus(i2c::Error::…)` for timer refusals | `TargetError::Wait(timer::Error)` |
  | PWM `wait_reload_until(&mut timer, end)`, `wait_reload_polling_until(end)` | `channel.blocking(&mut timer).wait_reload_until(end)`, `channel.polling().wait_reload_until(end)` |
  | `pwm::WaitError::Timer(..)`, `pio::WaitError::Timer(..)` | `Timer(timer::Error::Timeout)` becomes the plain `Timeout`; every other timer refusal becomes `Wait(timer::Error)` |
  | I²C target adaptor annotations `i2c::Blocking<'_, N, P, CORE>`, `i2c::Polling<'_, N, P, I>` | add the role: `i2c::Blocking<'_, N, P, CORE, Target>`, `i2c::Polling<'_, N, P, I, Target>` (`Controller` is the default) |
  | DMA `try_complete()` → `Option<Result<(), Error>>` | `Result<Try<()>, Error>` |
  | `dma::Polling<CORE, G>` (completion mode) | `dma::Polled<CORE, G>`; `dma::Polling` and `dma::Blocking` are now the wait adaptors |
  | DMA `wait(&mut timer, end)`, `cancel_until(&mut timer, end)` | `t.blocking(&mut timer).wait_until(end)` (IRQ channels), `t.blocking(&mut timer).cancel_until(end)` (either mode) |
  | DMA `wait_polling(end)` | `t.polling().wait_until(end)` (polled channels) |
  | `Channel::copy_polling(src, dst, Duration)` | `ch.polling().copy_until(src, dst, end)` (polled channels) |
  | `PioTxTransfer::prefill_polling(end)` on `&self` | `t.polling().prefill_until(end)` (either mode); needs `&mut t` |
  | `Deadline::after(Duration::ZERO)` → `Err(Timeout)` | `Ok` (already elapsed) |
  | `timer::Error` with the default enum layout | `#[repr(u32)]`: 4-byte size and alignment, which changes the layout of driver errors that carry it |

- **Breaking. STATIC.** The TX SM controls of a PIO DMA transfer are typed. `try_start_to_pio`
  returns a `PioTxTransfer`, which has them; `try_start_from_pio` returns a `PioTransfer`,
  which does not. `PioTransfer` still holds either direction: `PioTransfer::from(tx)` drops
  the TX controls where one path handles both.

  | Before | After |
  |---|---|
  | `transfer.start()` | `transfer.start_sm()` |
  | `PioTransfer::sync_start(&mut [&mut a, &mut b])` | `PioTxTransfer::sync_start(&mut [&mut a, &mut b])` |
  | `transfer.tx_fifo_level()` returning `Option<u8>` | `u8` (TX only) |
  | `TxStartError::NotTx`, `prefill_polling` returning `Invalid` on RX | do not compile |

- **Breaking. STATIC.** rp1-linux waits follow one convention. A method ending in `_until`
  takes an absolute `Instant`; the same name without `_until` takes a `Duration` and waits
  until `now + timeout`. Both return `Err(Timeout)` when nothing happened by then, and no
  wait is unbounded.

  | Before | After |
  |---|---|
  | `rx.recv(Some(t))` returning `Ok(None)` at the deadline | `rx.recv(t)` / `rx.recv_until(end)` returning `Err(Timeout)` |
  | `rx.recv_into(out, Some(t))` returning `Ok(0)` | `rx.recv_into(out, t)` / `recv_into_until(out, end)`, `Err(Timeout)` |
  | `rx.wait_for(Some(t))` returning `Ok(false)` | `rx.wait(t)`, `Err(Timeout)` |
  | `rx.wait(end)`, `channel.wait(end)`, `wait_set.wait(end)` | `wait_until(end)` (`wait(t)` takes a `Duration`) |
  | `fw.wait_ready(t)` | unchanged; `fw.wait_ready_until(end)` added |
  | `fw.wait_any(eps, end)` | `fw.wait_any_until(eps, end)` (`fw.wait_any(eps, t)` takes a `Duration`) |
  | `fw.wait_any_for(eps, Some(t))` returning `Ok(false)` | `fw.wait_any(eps, t)`, `Err(Timeout)`; data without its count is `Err(NotifyLost)` |
  | `tx.wait_writable(end)` | `tx.wait_writable_until(end)` (`wait_writable(t)` takes a `Duration`) |
  | `client.call(&req, Duration::ZERO)` to publish without waiting | `client.post(&req)`; a `call` past its deadline publishes nothing |
  | `recv(None)` (no deadline) | a finite timeout |

- **Breaking. STATIC.** An overwrite ring's `pop` reads the slot at `tail` once and does not
  wait. A slot being overwritten by the next lap (ring full, `BUSY` or the next lap's `seq`)
  is `Err(Lost(1))` at once instead of after up to 1024 retries; bulk loss is counted from a
  `head` read after the slot. A header the writer cannot produce at the observed `head` is
  `Err(Corrupt)` (wrong length: then `Err(Invalid)`, now also `Corrupt`) and `tail` stays, so the same error repeats
  until the slot changes; `NotReady` is no longer returned there.

- **Breaking. STATIC.** `rp1_link::OpenError::Rejected(StartupError)` carries a startup
  rejection from the status word the open read; `OpenUntilError::Rejected` is replaced by
  `OpenUntilError::Open(OpenError::Rejected(..))`. The generated `Token::prepare` takes only
  the log step; the lab hook is `__prepare_before_link` with rp1-hal's `test-hooks`.

- **Breaking. STATIC.** Names that only told the two link wires apart are gone.
  `rp1_link::notify::TicketIrq` is `HostIrq` and `TicketDoorbell` is `WakeDoorbell`
  (the generated `rp1::WakeDoorbellK` aliases keep their names). The Linux block
  handle `rp1_linux::BlockMap` is `Block`.

- **Breaking. STATIC.** NOTE schema 3 is the only link wire. Rebuild firmware,
  loader and Linux clients together.
  - Declarations: the `link_wake` key is gone. `host_irq = true` now requires a
    declared link.
  - Linux: `Firmware::open_legacy`, `Error::NoteVersion` and `linux-ping --legacy`
    were removed. Use `Firmware::open()`.
  - `cargo rp1 check --require-link-irq` was removed. `--require-link-wake`
    requires IRQ notification on every ring.
  - `rp1_proto::note`: `ELF_TYPE` and `VERSION` replace `ELF_TYPE_V3`,
    `LINK_WAKE_VERSION` and `VERSION_V2`. `wake::StartupError::StaleRequest` was
    removed. `Note::parse` and `note::descriptor` return the new `Error::Missing(kind)`
    for an absent mandatory record and `Error::Unsupported` for another envelope type
    or descriptor version. A NOTE without `LINK_WAKE` whose `LINK` names a host
    vector is refused. `Note::shm_area` returns the required shared-memory area.
  - Raw SHM callers use the session-bound `HeaderInit::begin`, `publish` and
    `Header::open`, and `RingRx::attach` for every ring. The per-ring sleep counter
    (`shm::wait`) was removed.
  - Firmware: the NOTE 2 notifier `rp1_link::notify::HostIrq`, the generated `try_enable` and
    `EnableError::NotRequested` were removed. The vector owner is `VectorOwner`.

- **Breaking. STATIC.** The V7 lab uses NOTE 3 `startup-probes` for the startup checks
  and the NOTE 3 `ping-test` image for delayed replies and terminal states. The NOTE 2
  ping firmware profile and launcher are removed. The polling comparison still uses
  the `ping-poll` feature.

- **Breaking. STATIC.** The DMA IRQ fixture images use NOTE 3 startup. Trigger
  the idle and loaded phases with `linux-ping 1`. The transfer and recovery
  matrices stay in separate images for each owner core.

- **Breaking. STATIC.** The PIO ownership, motion, state-machine and IRQ parity
  fixtures use the NOTE 3 ping trigger. The UART0 loopback report likewise uses
  the NOTE 3 session. Build the guest clients with the matching firmware.

- **Breaking. STATIC.** PIO DMA parity runs its quarantine check on a separate
  `quarantine` image. TX cancellation uses `tx-campaign` for disconnect and
  restart and `tx-matrix` for the transfer matrix. Each verifier takes both
  UART0 captures for its proof.

- **Breaking. STATIC.** DMA declarations generate `rp1::DmaChannel<N>` and
  `rp1::DmaMode` for their owner core. The controller owns the IRQ binding.

  | Before | After |
  |---|---|
  | `Channel<N, G, CORE>` | `rp1::DmaChannel<N>` (`Channel<N, M>` with a generated `Irq` or `Polled` mode) |
  | `p.dma.init_pio(&clocks)` | `p.dma.init(&clocks)` issues PIO-capable channels when the same core declares PIO |
  | `transfer.wait(&p.dma_irq, &mut wait, end)` | `transfer.wait(&mut wait, end)` |
  | `transfer.completed(&p.dma_irq).await` | `transfer.completed().await` |
  | `wait_polling` or `copy_polling` on an IRQ channel | Select `dma.irq = false` for polling completion |
  | Application polls the TX FIFO for its first word | `transfer.prefill_polling(end)` (historical; now `transfer.polling().prefill_until(end)`, see the wait-convention entry above) |

- **STATIC; HW 2026-12-04 for the lab rows of `docs/safety.md` §7** (one counted campaign of six
  cold boots, one per lab image; the earlier failed runs are listed there). Safety outputs without a lease (`docs/safety.md`). A product that
  declares `[package.metadata.rp1.safety]` (monitor core, owner core, `progress_ms`, the
  progress sources, the enable pin and the outputs with their safe levels and pads) and enables
  rp1-hal's `safety` feature gets `p.safety`. The declared pins belong to it: on the owner core
  one call per declared output, in declaration order (`gpio12(pwm.channel0, config)` for a PWM
  output, `gpio7()` for a GPIO output), forces and checks every declared pin first and returns
  the `Safe<T>` (`service -> Phase`, `arm_local`, `drive_local -> Result<(), Refused>`,
  `trip(code)`, `state`, `last_trip`; no way back to `T`; dropping it trips). `SafeSlot` hands a
  `Safe` to the interrupts of its core; `ThreadBeat` is a second progress source. The other
  core gets a `Reporter` (`trip(code)`, `state`, `last_trip`). The monitor runs on the monitor
  core's SysTick and the backstop on the other core's, both started before `main`; every
  terminal state of a core forces the outputs; the monitor offers and releases no arm while
  clk_sys is not PLL_SYS at 200 MHz (before `platform::prepare` both SysTicks tick every 4S),
  and an arm ends with `Reason::Clock` if it changes; a failed pin audit is recorded as
  `Reason::PinAudit` with its pin and register; a command whose store does not read back trips
  and is returned as `Refused::ReadBack`. `Outputs` is sealed (PWM, GPIO, `()`, tuples of up to
  four; a declaration with more outputs is refused). PIO outputs are refused until the PIO
  dead-man (S2). The rules are build errors (E7); both
  cores' `systick = true` is refused with the declaration, and so is `services.scmi`
  `core = "proc1"` in this version (the SCMI server stays on proc0, which may be either the
  monitor or the owner); a declaration without the feature or
  the feature without a declaration stops the build with the fix. Images without the
  declaration are unchanged.
- **Breaking. STATIC.** With `unstable-safety`, `gate::end(io, pins, core, state)` is the
  terminal-state step for any `CoreState`; `gate::fault` is `end` with `Fault`. `gate::force`
  and `gate::release` read back every register right after storing it. `lease::Reason` adds
  `PinAudit` and `Clock`. `gate::report_trip_with` stores the caller's details of a report under its
  number, inside the report's PRIMASK section.
- **Breaking. STATIC.** Each `cargo rp1 check --budget` row requires `package` and
  `declaration_sha256` from the product's FIRMWARE note. Update the digest when the row's
  declaration changes. Two feature variants of a package can have different declarations.
- **Breaking. STATIC.** `cargo_rp1::check` and `isram::verify` take ELF bytes.
  `check_instructions` uses the bytes of its parsed ELF without a separate path. The CLI checks, disassembles and bundles
  the same ELF snapshot.
- **Breaking. STATIC.** `cargo-rp1`'s `check_instructions` returns the exclusive instruction
  count and the resident tally from one checked disassembly. The separate `resident` function
  is internal. ELF checks require vectors and executable bytes to match the loader's placement.
- **Breaking. STATIC.** rp1-hal implements embedded-io 0.7 only and no longer implements
  embedded-hal 0.2. The features `eh02`, `eh02-adc` and `embedded-io-07` are removed.
  Depend on `embedded-io = "0.7"` for the UART stream traits. For the nonblocking UART
  traits use `eh-nb` (embedded-hal-nb 1). For a nonblocking ADC conversion, call
  `adc.try_start(channel)` once and then `adc.try_sample()` until it returns `Some`.
- **STATIC.** Alarm and SysTick assignment. A core may declare `periodic = "ALARMn"`, a
  dedicated alarm for an interrupt-driven control period (resource `periodic` and its `TIMER_n`
  binding), or `periodic = "wait_timer"`, which keeps the period on the core's wait alarm.
  `systick = true` gives the core `p.systick` (`rp1_hal::systick::SysTick<CORE>`, `start` with a
  whole number of clk_sys cycles up to 2^24, `stop`) and admits `#[interrupt(procN)] fn
  SysTick()`; the link fails without that handler. rp1-rt sets SysTick to priority 2 (SHPR3) on
  both cores, and each core's SysTick vector names its own handler. Restarting SysTick discards
  any pending tick from the previous period. The conflicting assignments
  are build errors ([declaration](declaration-and-note.md#132-アラームと-systick-の割当)).
- **Breaking. STATIC.** A dedicated `periodic = "ALARMn"` declaration requires the owning
  core's `#[interrupt(procN)] fn TIMER_n()` at link time.
- **Breaking. STATIC.** `rp1_proto::shm::HeaderInit::publish` takes a window and
  deadline check callback and reports `StartupError`. Generated startup supplies the check.
- **Breaking. STATIC.** `rp1_link::generated::StartupLayout` requires the
  NOTE's `required_caps` mask. The generated startup functions supply it and
  refuse requests that omit a required capability.
- **Breaking. STATIC.** The lab entry points that skip a protocol step exist only with the new
  `test-hooks` feature of their crate: `__reader_asleep_without_readback` and
  `__drain_without_readback` (rp1-proto, rp1-link), `__send_without_readback` and
  `__push_without_wake` (rp1-linux), `__record_stop_before_park` (rp1-rt, with `link-wake`), the
  probe mapping `rp1::link::__map_for_probe` and its helpers (rp1-build, rp1-link, rp1-hal) and
  `__configure_delivery_fixture` (rp1-build). rp1-build's `internal-delivery-fixture` is now
  `test-hooks`, and rp1-rt's `slot-mask-timing` is `test-hooks-slot-timing`. Only lab manifests enable it.
  The probe mapping is generated only for an image whose build script calls
  `rp1_build::__configure_with_probe`, whatever features other packages enable on rp1-build.
  `lab/shm-linux` is no longer a default workspace member: build it with `-p shm-linux`.
- **Breaking. STATIC.** The platform starts in two calls, each returning
  `Result<_, platform::InitError>`. `rp1::platform::prepare(&mut core, p.platform)` runs the
  clocks, the Linux blocks, the log, the warm-start check and the endpoint quiesce and returns
  a `Prepared`. `prepared.start()` installs the SCMI server, brings up the link, arms the
  PERSTn detector and returns the `System`. The steps and their order are those of the removed `rp1::platform::init`.
  The lab hook `__init_before_link` is now `__prepare_before_link`, returns a `Prepared`,
  and requires the firmware package's `test-hooks` feature.
- **Breaking. STATIC.** With `unstable-safety`, `Owner::service` samples the monotonic
  clock through `Outputs::now` after it issues IDLE. Remove the caller's time argument and
  include bus delivery and peripheral update latency in `Outputs::settle`.
- **Breaking. STATIC.** `System` carries the SCMI server as `sys.scmi`
  (`rp1_hal::scmi::Scmi<Proc0>`, not `Send`). `sys.scmi.stats()` replaces
  `platform::scmi_stats(&sys.pcie)` and `sys.scmi.deferred(|| ...)` replaces
  `platform::with_scmi_deferred(&sys.pcie, || ...)`, with the same context check, the same
  `Result` and the same budget. The two `&Pcie` functions are removed.
- **Breaking. STATIC.** `rp1_rt::Proc1Launcher::launch` returns `Result<Launched, LaunchError>`.
  `Launched` is a proof that proc1 left reset; it carries no time.
- **Breaking. STATIC.** The SCMI names live in `rp1_hal::scmi`: `scmi::{ScmiState, ScmiStats,
  scmi_state}` replace `platform::{ScmiState, ScmiStats, scmi_state}`, next to `scmi::Scmi`.
- **Breaking. STATIC, host-modelled; the relay image ran on hardware before this change, not
  with it.** The declaration names the core that serves SCMI:
  `[package.metadata.rp1.services] scmi = { core = "proc0" | "proc1", priority = 6 | 7 }`.
  Omitted, it is `core = "proc0", priority = 6`: proc0's IRQ57 serves, as before. rp1-hal's
  feature `unstable-scmi-proc1` and rp1-rt's `unstable-scmi-proc1` are removed; the declaration
  is the only way to choose the core. proc0's IRQ57 names rp1-hal's server as before; with
  `core = "proc1"` the generated code defines the relay (resident ISRAM) and proc1's server and
  its linker script binds IRQ57 and proc1's IO_BANK1 line to them. The ELF's
  `SCMI_WAIT_ALARMS` NOTE record names both wait alarms. `cargo rp1 check` checks each owner
  and vector against its generated wait dispatcher. Rebuild older proc1 SCMI images before
  checking them. A parked proc1 also
  keeps IO_BANK1's line serving. The platform types
  carry the serving core: `platform::Token<C>`, `Prepared<C>`, `System<C>` with `C` =
  `rp1_rt::Proc0` (the default type) or `rp1_rt::Proc1`. With `core = "proc1"`,
  `prepared.start(launched, &mut p.wait_timer)` takes the `Launched` proof, so proc1 is launched
  before it, waits at most 10 ms for proc1's ready report and decides once, with interrupts
  masked from its reads of the words and the TIMER through the decision store and DSB/SEV,
  whether proc1 serves: only if the report (stamped with the shared TIMER) came by that
  deadline, proc0 read it by that deadline, and the decision falls within `SCMI_DECIDE_US` of
  it. Abort returns `InitError::ScmiNotReady` and leaves LTSSM disabled.
  After Go, proc1 clears the channel, installs the server, enables its IRQ and publishes an
  arm report for the boot epoch. Success means proc0 observed the
  report before attempting PCIe bring-up. The TIMER read right after the word decides whether
  a report came in time, however late the wait returns. If it misses the 3 ms arm deadline
  from the Go decision's TIMER sample, `start` returns `InitError::ScmiNotReady(ScmiNotReady::ArmTimeout)`
  with LTSSM and the relay disabled. Go remains valid, so proc1 can arm later on the closed
  link. After successful startup, a dead proc1 leaves Linux with SCMI timeouts. proc0 serves
  only as a relay (`sys.scmi: ScmiRelay`: `relays`, `state`, `deferred`). The arm deadline
  is unmeasured on hardware. `p.scmi` of proc1 is `Result<Scmi<Proc1>, ScmiNotReady>`
  (`stats`, `deferred`): `ScmiNotReady::Platform` when proc0's `prepare` failed, proc0 parked on a panic
  or fault before deciding, or proc0 decided not to; `ScmiNotReady::Timeout` if proc1 missed the
  `SCMI_QUIESCE_WAIT_US` (1 s) observation deadline or proc0 did not decide in time. proc1 bounds these
  waits with its own `wait_timer`, so a proc0 that stops without notifying (HardFault,
  `status::stop`, a hang) does not hold it. A force left in TIMER `INTF` for that alarm returns
  `ScmiNotReady::Wait(AlarmUnavailable)` before the first wait enables its line, and a decision
  wait whose alarm fails polls the decision word until its horizon. proc0 checks its own wait
  alarm the same way before its first wait: it publishes Abort, so proc1 stops at once, and
  `start` returns `InitError::ScmiNotReady(ScmiNotReady::Wait(AlarmUnavailable))` instead of
  hanging in the alarm's IRQ (HYP: whether a force survives to these points is not verified on
  hardware). With `core = "proc1"`
  proc1's stack also gets the 768 B platform margin, a duplicate on proc1's line adds to the
  empty-entry streak (a force that never drops ends in quarantine), and `priority = 7` puts the
  serving line and the relay at 7. The build refuses `services.scmi` without
  `clock.authority = "rp1"`, a priority other than 6 or 7, `core = "proc1"` without
  `proc0.wait_timer`, `proc1.wait_timer` or `#[entry(proc1)]`, and `services.platform` other than `"proc0"`
  ([declaration](declaration-and-note.md#133-scmi-の担当コア)). `cargo rp1 check` prints
  `services scmi=procN declared_priority=P relay=…` from the new non-critical NOTE record
  SERVICES (the priority as declared, not checked against the image's IPR writes) and refuses
  vectors that do not match it: IRQ57 must be `__rp1_scmi_relay` when proc1 serves, proc0's
  IRQ53/IRQ57 the platform's handlers or both the default handler, the relay line IO_BANK1 bit
  0 and the record non-critical. `scmi::__vector::proc0_parked` and the generated
  `__rp1_scmi_park` are unsafe: only proc0's park may cancel proc1's start. With the declaration omitted, the code that proc0's
  IRQ57 and IRQ53 reach is the same as before after address normalisation, in every CI image;
  the images are not byte-identical (the NOTE has the new record, the start path changed).
- **STATIC.** The boot epoch skips 0 when it wraps (`rp1_proto::status::next_epoch`): words
  zeroed at image load never match a boot (proc1's start handshake, the link's `BOOT_EPOCH`).
  Every image's proc0 startup changes by that comparison.
- **STATIC.** `stack-paths` counts a configurable fault nested on the SCMI handler's frame:
  proc0's platform share is `H57 + Hfault + H53 + Hhard + 4 · F` (largest 568 B of the 768 B
  margin) and proc1's, when it serves, `Hscmi + Hfault + Hhard + 3 · F`. When the NOTE names
  proc1 as the SCMI serving core it requires `__stack_margin1` and `stack_static1=PASS`; CI
  checks it on the relay image.
- `#[rp1_rt::resident(isram)]` places a resident function first in `.isram` (both cores load
  it), and `#[rp1_rt::resident(shared)]` a `SharedSafe` static in `.shared`. `cargo rp1 check`
  also counts the functions resident code reaches through any number of direct calls and prints
  that count against the `resident_reach` baseline of a `budgets.toml` row (a warning, not a
  failure: the count differs between images).
- `#[rp1_rt::resident]` is a placement mark for the part a later application reload must
  leave in place. Reload is not implemented, and nothing keeps running through one; the mark
  only chooses sections. **STATIC:** a function goes to `.text.rp1_cold.rp1_resident.<name>`,
  first in `.text.cold` in shared SRAM, and a `static` to `.bss.rp1_resident.<name>`. The SCMI server's code (IRQ57 handler, `serve`,
  `Server::answer`) and the PERSTn detector (IRQ53) carry the mark. The server state does not,
  because its own section changes IRQ57's code at opt-level "z". The attribute is hidden from
  the documentation: rp1-hal and generated code use it, applications have no use for it yet.
  `cargo rp1 check` prints the resident functions and the count of their direct calls to code
  that is not resident, and compares it with the `resident_calls` baseline of a `budgets.toml`
  row. A higher count is a warning, not a failure.

- **STATIC.** DMA IRQ40 arms channel signaling before CHEN and
  retains completion for deadline-bounded WFE waits and async wakers.
  **HW · 2026-11-29.** On both cores, pre-arming delivered long SRAM and
  PIO TX completions and channel W1C deasserted the IRQ line. Counted D-IRQ
  passed on both cores, and again in the **2026-12-01** async-completion campaign.
  [What it proves and what it does not](evidence/dma.md#irq40-delivery-campaigns-d-irq). A DMA declaration with a same-core wait timer
  generates IRQ waits and async completion by default. Set `irq = false`
  in the DMA declaration for a polling-only controller.
- **STATIC.** `transfer.completed().await` replaces `terminal_notification`
  and the `try_complete` or `wait` that had to follow it. It returns the proven
  outcome, including the PIO request ACK. A fault or cancellation with an
  unproven stop stays pending until the channel reports again. `Recovering` means
  that no interrupt can report it any more.
- **STATIC.** `dma::Error::Quarantined(CH_INTSTATUS)` replaces `Aborted` and also
  reports a faulted PIO request ACK. The claims stay held for the firmware epoch.
  Every refused start is `Busy`. Drop gives a running ACK 20 µs. `cancel_until` and
  Drop stop an ACK whose request has not arrived and keep the claims.
  [What to do for each outcome](dma.md#ownership)
- **STATIC.** `wait_polling` no longer cancels on timeout. Like `wait`, it keeps the
  transfer and its claims. Call `cancel_until` to stop it. Both return `Recovering`
  at a deadline that finds a fault or cancellation without its stop proof.
  `copy_polling` still stops its own copy.

- **STATIC.** The generated udev rules make `rp1:header` 0440, and `rp1-linux` opens it
  read-only. Clients built before this change open it for writing: under the new rules they
  need root or a rebuild. The shared memory name `timer` is reserved for a built-in node.
  **HW · 2026-12-01** (kernel 6.12.75+rpt-rpi-2712, udev 257, one boot, uncounted):
  `rp1:header` was 0440 root:rp1 and the other seven `rp1:*` nodes 0660. A non-root group
  member opened `rp1:header` read-only and got EACCES for writing; a user outside the group
  got EACCES on every node. New clients worked as a non-root group member. A client built
  before this change failed with EACCES as a non-root group member and worked as root or
  under the old rules. `udevadm control --reload` alone did not change existing node modes;
  `udevadm trigger --action=add --subsystem-match=uio` did. `rp1:timer` stays 0660 until its
  node exists: a DT built before the name was reserved may still have a region called `timer`.
  **Breaking.** `rp1_proto::uio::READ_ONLY` is `[&str; 1]` (only `rp1:header`).

- **STATIC. Breaking.** A PIO program that reads STATUS (`mov x, status`)
  needs `PIOBuilder::mov_status(MovStatus::TxLessThan(n))` or `RxLessThan(n)`.
  Before, STATUS compared against level 0 and never read all ones. `BuildError`
  gains `MovStatus` and `Readback`. `build()` returns `MovStatus` when the setting
  is missing, `n` is 0, or `n` exceeds the selected FIFO's capacity. The capacity
  check goes beyond the design's `n == 0` rule because a larger `n` always reads
  all ones. `build()` reads EXECCTRL and SHIFTCTRL back and returns `Readback`
  on a mismatch, with the SM and pins released. A match on `BuildError` needs
  both new variants. [MOV STATUS](pio.md#mov-status)
- **STATIC.** The `unstable-deadman` feature exposes the PIO dead-man for its
  lab probe. It is unstable and not covered by the 1.0 freeze.

- Owned bank-0 GPIO pins expose `pad_config` and `set_pad_config` for pull, drive strength,
  slew rate and Schmitt trigger settings. Use `into_input_with_pad` or `into_output_with_pad`
  to supply a configuration at mode transition. PWM outputs expose the routed pin via
  `pin_mut` while disabled.
- Firmware rates use `rp1_hal::fugit::HertzU32`. Import `fugit::RateExtU32` from the HAL for
  literals such as `10.MHz()` and `115_200.Hz()`. Read the platform rates with `Clocks::sys`
  and `Clocks::uart`, SPI SCLK with `Spi::frequency`, and the ADC and PWM clocks with
  `clock`. Use `Config::with_frequency` for SPI's rate limit. TOML rates and SCMI values
  remain integer hertz.
- `Timer::now` returns a 64-bit microsecond instant. Use `Deadline::after(timeout)?`
  or `Deadline::at(instant)` for an absolute deadline with a maximum usable horizon
  of `i32::MAX` µs. For raw alarm ISRs, use `alarm.try_arm(timer.now_32() + 10.millis())?`
  and `alarm.try_expired()` in place of `schedule` and `finished`. `try_arm` also accepts
  a full-width instant or deadline. Timer operations use the flat `timer::Error`.
- Declare `wait_timer = "ALARM1"` on the owning core. Replace
  `Timer::new().delay(10.millis())` with `p.wait_timer.delay_ms(10)` after importing
  `embedded_hal::delay::DelayNs`. The IRQ delay rejects handler and masked contexts,
  including Slot borrows. Use `p.wait_timer.delay(10.millis())?` to handle errors or
  `Timer::delay_polling` to choose a busy wait explicitly.
- Use `fugit::ExtU32` for durations such as `10.millis()` in `WaitTimer::delay`,
  `Deadline::after`, `uart.polling().set_read_timeout` and the DMA wait APIs.
- Proc0 gets its clocks from `rp1::platform::prepare`. Proc1 uses
  `Clocks::wait_from_proc0(&core, timeout)`. Pass `0.micros()` for a single attempt.
- `Uart::split` gives a `Tx` and `Rx` for use in main and an ISR on the owning core.
  Each half exposes its own IRQ status and mask operations. Both `Uart::enable_rx_interrupt`
  and `Rx::enable_interrupt` enable the RX threshold, timeout and error interrupts.
  Acknowledge receive error interrupts with `clear_interrupt`. Use `Uart::join` before
  releasing or cancelling the UART. The pin route traits are `TxPin` and `RxPin`.
- Declare `dma = { channels = [0, 2], pool = { slots = 2, bytes = 1024 } }` to get
  `p.dma_pool` and the selected channels. Use
  `ch.copy_polling(&mut src, &mut dst, duration)` with borrowed pool leases.
  `Transfer::try_complete` replaces `poll`. `wait_polling(end)` replaces `wait`.
- `try_cancel` and timer-backed `cancel_until` replace `cancel` and `dma::Stopped`.
  `try_reclaim` ends a transfer borrow after a proven stop. Drop is bounded and can
  quarantine both slots for the rest of the epoch. `dma::Error` is `#[non_exhaustive]`.
- **STATIC.** A DMA-owned TX SM can start after its FIFO is prefilled.
  `PioTransfer::sync_start` starts up to four prefilled TX SMs together.
  Use IRQ40 with a same-core wait timer for DMA completion. Wait for the
  waveform separately before reclaiming the SM. A cancelled or failed
  transfer keeps its channel, FIFO and SM until stop and request retirement
  are proven. Quadrature, finite step/dir and PWM capture examples are
  included. **HW · 2026-11-30 JST.** Idle and loaded loopback captures
  met the Gray, STEP/DIR, synchronized-start and PWM capture bounds.
  [PIO DMA guide](pio.md#dma-fifos)
- SRAM-to-DDR copies require `unsafe Channel::start_raw` and an independent outbound
  drain and mapping proof.
- **Breaking. STATIC.** The experimental DMA-backed SHM ring writer and its opt-in
  Cargo feature were removed from rp1-link, rp1-hal and rp1-proto. Use the CPU ring
  writer (`RingTx::push_slice` in rp1-proto or `RingTx::send_slice` in rp1-link).
- **Breaking. STATIC.** rp1-linux `BlockMap::begin_write` on a `writer = "both"` block
  returns `Err(Busy)` while the sequence is odd. The block does not record who left it odd:
  RP1 holding the section, RP1 fencing it after a failed DMA, or a Linux writer killed inside
  its section. Before, Linux reopened the section in all three cases. An RP1 reset
  reinitializes the block. A caller that can rule out the RP1 cases (its own writer exited, or
  RP1's writes were drained by an independent check) may call `unsafe BlockMap::reclaim`,
  which closes an open section and does nothing on an even sequence. `Error::Busy` now also
  covers this case.
- **STATIC.** The Linux startup wait returns `Error::Startup(Initialization)` at once when
  `PLAT_PCIE` reads DetectorOff (or an undefined word) and no startup result is published,
  instead of `Timeout` at the deadline: proc0 refuses startup in that state without
  publishing a result. A link that already published Ready still attaches.
- **STATIC.** With link wake, the loader's final-DTB check refuses any enabled node other than
  the one `rp1:irq` UIO node whose interrupts (direct, inherited `interrupt-parent` or
  `interrupts-extended`) name RP1 vector 29. A malformed RP1 interrupt specifier on any enabled
  node fails the check, since it cannot be checked for vector 29.
- **Breaking. STATIC.** `rp1_build::overlay::udev_rules` returns `Result<String>` and refuses a
  group name the declaration would refuse (empty, or anything but `a-z`, `0-9` and `_`).


## Peripheral migration

STATIC (2026-11-27). UART, SPI and I²C expose the existing synchronous engines
through `.polling()`. The controller types and `Parts` name the required pin tuple.
Declarations generate aliases such as `rp1::Uart1` and `rp1::Uart1Pins`.
UART and I²C accept a baud rate or bus speed directly as well as a `Config`.

| Before | After |
| --- | --- |
| `p.uart1.init(&clocks, 115_200.Hz())?` | `p.uart1.init(&clocks, 115_200.Hz())?` (with an owner-preserving error type) |
| `tx.write_all(bytes)?` and `rx.read_byte()?` | `tx.polling().write_all(bytes)?` and `rx.try_read_byte()?` (historical; `try_read_byte` now returns `Result<Try<u8>, _>`) |
| `if tx.try_write_byte(byte)` and `if tx.try_flush()` | `if tx.try_write_byte(byte)?` and `if tx.try_flush()?` (`Busy` after cancellation). Historical: both now return `Result<Try<()>, _>`; see the wait-convention entry at the top |
| `spi::Device::new(bus, cs)` | `spi::Device::new(bus.polling(), cs)` |
| `p.i2c1.init(&clocks, Speed::Standard)?` and `bus.write(addr, bytes)?` | `p.i2c1.init(&clocks, Speed::Standard)?` and `bus.polling().write(addr, bytes)?` |
| `spi::Parts<0, 11, 10, 9>` | `spi::Parts<0, rp1::Spi0Pins>` for a declared instance |
| `token.init(tx, rx, &clocks, baud)` | `uart::Parts::new(token, uart::Pins::builder().tx(tx).rx(rx)).init(&clocks, baud)` |
| `driver.free()` and `driver.abort()` | `driver.try_free()` for an immediate check or `driver.free_polling()` for the bounded wait. Use `driver.try_cancel()` to request stop before collecting parts. |
| `e.resources` and `e.driver` | `e.try_into_parts()` or `e.try_recover()` on a peripheral initialization error. On a release error, `e.into_driver()` returns the driver and `e.into_parts()` returns it with the cause. |
| `PadConfig { pull: Pull::Up, ..PadConfig::INPUT_DEFAULT }` | `PadConfig::INPUT_DEFAULT.with_pull(Pull::Up)` |

Propagate UART, SPI and I²C initialization errors with an outer error that
retains the owner, or explicitly handle recovery.

`Pin::erase()` moves ownership to an `ErasedPin` of the same mode. A failed
number match in `try_into_pin` returns that owner.

## IRQ link wake

**STATIC.** Firmware that declares no shared memory emits NOTE schema 3 without
`LINK_WAKE`. Link rings default to IRQ. Use `notify = "poll"` on a polled ring.
An IRQ link manifest declares the startup doorbell and proc0's wait timer:

```diff
 [package.metadata.rp1]
+startup_doorbell = 26

+[package.metadata.rp1.proc0]
+wait_timer = "ALARM1"
+
 [package.metadata.rp1.proc1]
 doorbell = 27
 host_irq = true
```

Keep existing SHM declarations. Upgrade the firmware, loader, DT and Linux client
together. See the dual-core example for request-driven startup and endpoint
calls. A generated `IO_BANK0` dispatcher services the link and then calls the
application handler for pending `gpio_irq` sources. A custom doorbell handler owns
the data force and calls `ack_and_signal()`. The dispatcher owns the startup force.
Set the shared line to the GPIO handler's priority in 2–5 before starting the
link. The linker requires `IO_BANK0` when the manifest declares `gpio_irq`.

The NOTE uses ELF type `0x52503103` and DT `rp1,abi = <3>`. For IRQ links, the
`LINK_WAKE` mailbox reserves link SRAM `0xc0..0xff` and the DDR header is version 2.

**STATIC.** Startup requires `STARTUP_WAKE` and uses IRQ/WFE.
`enable_on_request` starts the window initialization timeout when it receives
Linux's request. `enable` also supports an absolute deadline for the whole
startup. `RPC_REPLY_WAKE` allows IRQ RPC requests to encode a reply-wake flag as
`seq = index ^ 0x80000000`. The full 32-bit ring index still wraps.
The caller arms a reply ticket only if its local reply scan is empty.
When the peer offers no reply-wake capability, the client uses the ticket fallback in protocol §3.4.

The RTT profile runs back-to-back RPCs with the dual-core lab service
loop in ISRAM. A call that blocks also pays for notification and kernel
dispatch.

**STATIC · 2026-11-27.** The Linux receiver and RPC client share one
exclusive nonblocking UIO listener. The listener is acquired at
`wait_ready`. A competing session returns `Busy`. At the time, relative
waits accepted `None` to block indefinitely; that was removed later (see the
timeout convention above). Explicit wait methods accept a monotonic absolute
deadline.
A WaitSet can take a
confirmed disconnect from an independent supervisor and invalidate the
session with `PeerDown(Supervisor)`.

### Before

```rust,ignore
if rx.wait(Some(budget))? {
    consume(&mut rx)?;
}
```

### After

```rust,ignore
let end = Instant::now() + budget;
rx.wait_until(end)?;
consume(&mut rx)?;
let index = fw.wait_any_until(&mut [&mut a, &mut b], end)?;
```

For a camera fd alongside the link, use level-triggered polling. Dispatch
the link flags after every poll return, then service the camera. Drop the
set to release its receiver borrows before consuming a message.

```rust,ignore
let end = Instant::now() + budget;
let index = {
    let mut readers: [&mut dyn rp1_linux::Waitable; 2] = [&mut first, &mut second];
    let mut set = fw.wait_set(&mut readers)?;
    let mut state = set.prepare(end)?;
    loop {
        match state {
            rp1_linux::WaitState::Ready(index) => break index,
            rp1_linux::WaitState::Armed => {
                let events = poll_until(camera.as_fd(), set.as_fd(), end)?;
                let result = set.dispatch(events.link_revents);
                if events.camera_readable {
                    service_camera(&mut camera)?;
                }
                state = result?;
            }
        }
    }
};
receive_ready(index, &mut first, &mut second)?;
```

When the wait finds data at the deadline without an IRQ count, it increments
`late`. Explicit readiness waits can return `NotifyLost` and leave the
data available. Relative readiness waits, receives and RPC accept it.
`PeerDown` carries the terminal reason, a restart or verified link loss.
Update matches on `Error::PeerDown { .. }` to
`Error::PeerDown(PeerDown::Terminal { .. })`. A known reset requires
dropping the old session and quiescing its writers before reopening.

**HW / STATIC · 2026-11-27.** In B1, an owner panic or UsageFault
produced no pulse. A finite wait checks terminal status at its deadline.
A hung owner that publishes no terminal record can yield `Timeout`.
Use `Monitor` heartbeats or an independent supervisor for bounded
detection, especially during indefinite waits. The dual-core owner
checks local terminal records before sleeping.

**STATIC.** Startup publishes one request and waits on the IRQ
ticket until the deadline, with no periodic recheck. An IRQ reject
channel needs `CREDIT_WAKE` and notifies space only when the writer
armed a credit; without it, opening the channel returns `Unsupported`.
RPC reserves response slots and uses neither. The strict DMA publication
contract remains reserved.

**HYP · 2026-11-27.** Physical delivery through MSI-X/UIO and the posted
window ordering still require hardware verification.

## UART1 synchronous waits

**STATIC · 2026-11-27.** Declare UART1 and `wait_timer` on the same core.
The declaration generates the UART1 handler and keeps the IRQ in
`rp1::Uart1Parts`. The initialized driver and both split halves can use
`blocking(&mut p.wait_timer)`. For a raw handler, set
`custom_uart1_handler = true` and supply `#[rp1_rt::interrupt(procN)] fn UART1()`.
This gives the app `p.irq.UART1` and a UART with immediate I/O and explicit polling.
See the [peripherals UART example](../examples/peripherals/src/uart.rs).

| Before | v0.2 |
|---|---|
| `uart.polling().read(&mut buf)?;` | `uart.blocking(&mut p.wait_timer).read(&mut buf)?;` |
| `tx.polling().write_all(bytes)?;` | `tx.blocking(&mut p.wait_timer).write_all(bytes)?;` |
| Manual time checks around `try_read_byte` | Create one `Deadline` and share it across `read_exact_until`, `write_all_until` and `flush_until`. |
| Polling from an ISR or critical section | **Breaking.** `polling()` read/write/flush, the explicit `*_polling` waits and `free_polling` require unmasked thread mode on every instance. They report `WrongContext` or `Masked` when a wait would run. Use bounded `try_read_byte`, `try_write_byte` and `try_flush` in an ISR. |

UART1's blocking adapter waits for RX watermark, RX timeout or receive error,
or for the TX watermark when the FIFO is full. Below the RX watermark, a lone
byte wakes on the PL011 RX timeout about 32 bit times after its stop bit
(about 280 µs at 115200 baud). Lower IRQ latency needs the planned FIFO and
watermark configuration. Physical flush uses a baud-derived alarm and confirms
BUSY has cleared. A TX timeout leaves the queued bytes
transmitting. Retry flush, or rejoin the halves and request reset. An RX timeout
retires its wait while keeping incoming bytes and their status available.
Handler or masked calls fail, and a disabled IRQ or alarm is reported as an
error. The default RX budget is 100 ms and TX uses its baud-derived FIFO budget.
Use `with_timeout` to override the adapter budget. Zero expires immediately.

Both synchronous adapters expose embedded-io 0.7 I/O and readiness.
UART read, write and flush also implement the native nonblocking serial traits
on the raw driver and its corresponding halves with `eh-nb`.
Overrun maps to `InvalidData`.

UART0 and UART2–4 offer immediate operations and explicit `polling()`.
UART0's boot log sink continues to use its dedicated bounded path. UART5 is
unrouted on bank 0. Polling methods accept an absolute deadline with
`read_polling`, `write_polling` and `flush_polling`.


## SPI0 synchronous waits

**STATIC · 2026-11-27.** Declare `spi0` and `wait_timer` on the same core for
`rp1::Spi0Parts` and a generated handler. Initialize as before with
`p.spi0.init(&clocks, Config::new(1.MHz(), MODE_0))?`. For a raw handler,
set `custom_spi0_handler = true` and provide
`#[rp1_rt::interrupt(procN)] fn SPI0()`. This exposes `p.irq.SPI0` and the
raw mask and status methods.

| Before | v0.2 |
|---|---|
| `bus.polling().transfer(&mut rx, &tx)?` | `bus.blocking(&mut p.wait_timer).transfer(&mut rx, &tx)?` on managed SPI0 |
| `Device::new(bus.polling(), cs)` | `Device::new(bus.blocking(&mut p.wait_timer), cs)` on managed SPI0 |
| Polling timeout restarted on each FIFO progress event | One absolute deadline for each call or transaction, including CS delays and flush. The default is 100 ms. Share a deadline with `transfer_until`, `flush_until` and `transaction_until`. |
| An exchange error re-enabled the controller implicitly | Call `try_recover` after an admitted transfer faults or times out. The driver confirms stop before clearing stale state and re-enabling. |
| Polling bus operations from a handler or critical section | **Breaking.** `polling()` transfer, flush and reconfiguration, and `free_polling` require unmasked thread mode on every instance and otherwise return `WrongContext`. Use `try_read_word`, `try_write_word` or `try_start_transfer` in an ISR. |

SPI0's IRQ adapter uses WFE for RX and TX FIFO waits and the dedicated timer
for shifter and CS-delay waits. Explicit `polling()` remains available on all
supported controllers. The native transfer handle borrows both buffers.
With `eh-nb`, the native driver also implements
`embedded_hal_nb::spi::FullDuplex`.

## I2C1 synchronous waits

**STATIC · 2026-11-28.** Declare `i2c1` and `wait_timer` on the same core
for the generated `rp1::I2c1Parts`. Initialize with
`p.i2c1.init(&clocks, Speed::Standard)?`.

| Before | v0.2 |
|---|---|
| `bus.polling().write_read(addr, tx, rx)?` | `bus.blocking(&mut p.wait_timer).write_read(addr, tx, rx)?` on managed I2C1 |
| `i2c::Parts<1, rp1::I2c1Pins>` in application arguments | `rp1::I2c1Parts` on managed I2C1 |
| Each FIFO step could restart the 100 ms timer | One 100 ms transaction budget. Override it with `with_wait_config` or supply an absolute deadline. |
| Polling operations, speed changes or release in an ISR or critical section | **Breaking.** Explicit polling requires unmasked thread mode and returns `WrongContext` otherwise. Use the native `try_start_transaction` and bounded `try_complete` from a handler. |
| A successful disable after any transfer error permitted reuse | After timeout, arbitration loss, other non-NACK errors or cancellation, call `bus.try_recover()?` before starting a new transaction. NACK permits reuse if the controller stopped. |
| Application-owned raw I2C1 mask and status methods | Set `custom_i2c1_handler = true`, define `#[rp1_rt::interrupt(procN)] fn I2C1()`, and use `p.irq.I2C1`. |

| Instances | Wait modes |
|---|---|
| I2C1 with the generated handler | IRQ/WFE, explicit polling |
| I2C0, unmanaged I2C1, I2C2–3 | Explicit polling |
| I2C4–6 | No bank-0 route |

## ADC0 one-shot waits

**STATIC · 2026-11-28.** A same-core `wait_timer` and `adc = {}` generate
the IRQ52 handler, `rp1::AdcParts` and `rp1::Adc`. Declare
`custom_adc_handler = true` to retain `p.irq.ADC_FIFO` and link a raw handler.
When `wait_timer` is conditional, its feature controls the parts type and
raw IRQ field. The temperature sensor is powered during setup.

| Before | After |
|---|---|
| `adc.read(TEMPERATURE)?` | `adc.blocking(&mut p.wait_timer).read(TEMPERATURE)?` |
| `adc.read_temperature()?` | `adc.blocking(&mut p.wait_timer).read_temperature()?`, or `adc.read_temperature_polling()?` for an explicit busy wait (historical; now `adc.polling().read_temperature_until(end)?`) |
| `adc.read(ain)?` | `adc.blocking(&mut p.wait_timer).read(&ain)?` using a typed board input, or `adc.read_polling(&ain)?` (historical; now `adc.polling().read_until(&ain, end)?`) |
| `let mut input = Input::<4>` and a completing `OneShot::read` | `adc.try_start(TEMPERATURE)?`, then `adc.try_sample()?` until it returns `Some` (historical; now until it returns `Try::Ready`) |
| `adc.free()` | `adc.try_free()`, with ownership retained on error. If needed, use `adc.try_cancel()` until recovery succeeds. |
| `token.init(clocks)?` converting to `adc::Error` | Preserve `adc::InitFailure` or its recovery owner in the caller's error. |

The spellings in this table are those of the 2026-11-28 release; the wait-convention entry
at the top of this file gives the current ones. The synchronous IRQ and explicit polling
methods reject handler or masked calls. Use `try_start` and `try_sample` for immediate I/O.

## PWM migration

**STATIC · 2026-11-27.** PWM configuration uses typed rates or nanosecond periods
and has a separate native compare path. Import `pwm::{Config, DutyTicks}` and
`fugit::RateExtU32` for the calls below.

| Before | After |
| --- | --- |
| `output.set_period_ticks(50_000)?` | `let actual = output.configure(Config::from_frequency(1.kHz()))?` while disabled |
| `output.period_ticks()` | `output.actual().cycle_ticks()` |
| `output.set_duty_ticks(12_500)?` | `output.try_set_duty_ticks(DutyTicks::new(12_500))?` |
| `output.enable()?` | `let mut output = output.enable().map_err(\|e\| *e.error())?` to return a plain `pwm::Error` |
| `output.disable()?` | Match `output.disable()`. On error, recover the running owner and retry or call `e.into_driver().abort()`. |
| `output.free()?` | After disabling, call `output.try_free()`. Handle its `FreeError` to recover the disabled output on failure. |
| `output.abort()` | Available in either state. A bare running channel can also call `channel.abort()`. |
| `output.pin_mut()` | Call while disabled. |
| Exhaustive match on `pwm::Error` | Add a wildcard arm for the `#[non_exhaustive]` enum. |

`enable` and `disable` return the original state through `TransitionError` on failure.
Use `e.into_driver()` to retry, or `e.into_parts()` to recover the state and error.
`Output` and `Channel` default to `Disabled`. Specify `Running` for an enabled one.
The embedded-hal `SetDutyCycle` adapter works in either state.

## Serial IRQ waits

STATIC. The blocking adapter type parameters changed order. Supply both
const arguments when naming an adapter type.

| Adapter | Before | After |
| --- | --- | --- |
| SPI or I²C | `Blocking<'a, Pins, CORE, N>` | `Blocking<'a, N, Pins, CORE>` |
| UART, including the half adapters | `Blocking<'a, CORE, N>` | `Blocking<'a, N, CORE>` |

## SPI2 and SPI5 IRQ qualification

HW (2026-11-29, one cold boot). SPI2 (IRQ21) and SPI5 (IRQ24) passed the
proc0 NVIC sweep, detached loopback, deadline and re-arm tests, and all-pad
equality. Timing was measured after the Linux root console appeared. With no
SCMI activity in the flush scopes, each controller completed 9,000 flushes
with a 3 µs maximum residual, at the qualification limit. The earlier
18,000 flushes per controller used the previous tail timing. An IRQ57 burst can
add ISR time to a thread-mode flush.

HW (2026-11-29, two phase-swept cold boots). Linux clock-summary reads drove SCMI
traffic during 9,000 flushes per path, controller and boot at 1 MHz.
Both controllers measured 3 / 5 µs p99 / max on the default path and
3 / 3 µs with `with_scmi_deferred`. Both boots covered the earlier late
alarm phase on both controllers. IRQ57 was observed pending and entered
zero times in the deferred scopes. All 4,800 traced SCMI replies succeeded.
See [SPI hardware proof](spi.md#hardware-proof).

STATIC. On proc0, declare `spi2` or `spi5` with `wait_timer` for managed IRQ
waits. Set `custom_spi2_handler = true` or `custom_spi5_handler = true` for
the matching raw binding and supply the proc0 handler. A managed declaration
generates Parts with an IRQ capability. Update explicit Parts and driver type
annotations accordingly. Proc1 declarations use polling.

## Interrupt priorities

STATIC (2026-11-28). See [Interrupt priorities](interrupts.md#優先度).

- SCMI IRQ57 moves from priority 1 to 6. User ISRs at priorities 2–5 and
  core-local `Slot` borrows that mask priority 6 can now delay SCMI. Count
  these delays and time in `interrupt::free` toward the
  [SCMI workload budget](interrupts.md#優先度).
- `Line<IRQ, P>` and `Binding<S, IRQ, CORE, P>` have a trailing priority policy type.
  Ordinary line and binding types can omit it. A generated doorbell-only line uses
  `FixedDoorbell` at priority 5. An application sharing a generated line uses
  `SharedDoorbell` and can set priority 2–5 before enabling it or passing it to
  the generated link startup or open method.
- Let the compiler infer the parameters of `WaitTimer::wait_irq_until`,
  `WaitContext::check_irq` and `ThreadGuard::check_irq`. With explicit parameters,
  insert `P` after `CORE` and before the return type parameter, when present.
- Use `Priority::control::<P>()` for priorities 2–4. A handler using a core-local Slot
  can use `Binding::set_slot_priority::<P, _, _>(&slot)` or
  `Slot::control_priority::<P>()` to check its ceiling at compile time.
- `sys.scmi.deferred(|| ...)` defers IRQ57 during bounded proc0
  thread work. Keep SCMI-dependent calls outside the scope.
- `Pcie` no longer implements `Send`. Retain it in proc0 thread mode. Use
  `pcie_state()` or `scmi_state()` for the published state from either core.

## Latest-value region

- **Breaking · STATIC.** Concurrent writes and reads through `LatestTx::attach` and
  `LatestRx::attach` require an I/O mapping shared with an external processor.
  Serialize conflicting accesses when using ordinary Rust memory.

## SCMI serve path

STATIC unless marked HW. See [SCMI serving time and occupancy](interrupts.md#scmi-の処理時間と占有)
for the relay measurements and control-loop placement.

- **Breaking.** `ScmiStats`: three fields removed: `max_serve_all_us`,
  `serve_without_irq53_n` and `max_serve_without_irq53_us`. It keeps `requests`,
  `duplicates` and `spurious57`. IRQ57 no longer reads the timer. The serve times
  live in the lab now: `lab/scmi-starvation` wraps the IRQ57 and IRQ53 vectors and
  reports them, and `lab/scmi-latency` records the cycles of each IRQ57 entry.
- SCMI reads each register of a fixed clock once per request. The second read is
  gone, so a register that changes after its read is not detected within that
  request. The next request to the same clock reports it. Responses to every other
  register state are unchanged.
- `Server::new` checks that every generator's parent has a legal divider and that
  every AUXSRC selector fits five bits and names one parent only
  (`Generator::is_valid`). `Generator::choose` panicked on such a table before and now
  relies on the check. The table of this crate is checked at build time.
- **HW · 2026-12-01, diagnostic, not a counted run.** One cold boot of each image,
  cycles assuming proc0's SysTick at 200 MHz. The IRQ57 occupancy bound (20,000
  cycles or less in any 1 ms) fails and is unchanged. While Linux discovers the
  clocks at boot, timed spans cover at least 51,049 cycles with the peer core in WFE
  and 83,261 with it busy in shared SRAM (before the change 105,963 and 146,344).
  Replay excluded two boot entries per image with ambiguous SysTick wraps. The records
  are layout v2, without the batch length or the alarm's exit tick: the figures assume
  batches under 35.8 min and alarm delivery within 41.9 ms, and the current `analyse.py`
  judges such a run UNDECIDED at best. During the later
  `clk_summary` reads: 13,334 with the peer in WFE, within the bound, and 22,581
  with it busy in SRAM, over it (before 28,222 and 47,565). The boot-time burst and
  the occupancy are open.
- **HW · same diagnostic.** The timed 4/5/10-read rows for RATE_GET and CONFIG_SET
  met their bounds. Linux generator RATE_GET p99 was 1,086 with the peer in WFE and
  1,847 in SRAM. Fixed-clock RATE_GET max was 1,293 and 2,170. The 6-read
  CONFIG_SET for PWM clock IDs 8/9 had zero samples in both images. RATE_SET max
  was 1,923 and 3,256, and CLOCK_ATTRIBUTES max was 1,783 and 3,031, against
  bounds of 3,200 and 4,800. The priority 2 alarm overlap difference was at most
  56 against a bound of 200. Linux traced 12,000 replies per image without an error.
- Unproven: RATE_SET to a generator with two parents (dma, eth; none was sent). The
  RATE_SET stimulus was i2s only, so the worst single-parent rate is unmeasured.
  The SRAM boot image had no overlap in the 400-cycle bin with the peer in WFE.
  With the peer busy in SRAM the former p99 target of 1,900 is not met (2,170).
- **HW · 2026-12-08, two cold boots, lab `scmi-preempt`, diagnostic.** One clock
  request from Linux holds off proc0's thread, and a running priority-7 handler, for
  5.350–9.765 µs at p50, depending on the message (RATE_GET 5.350–6.380, CONFIG_SET
  6.085, RATE_SET 9.765), with proc1 in WFE. Messages at clock discovery took 3.315–8.895
  µs. These values subtract the steady quiet pass derived from the batch lengths (49 cycles);
  the first version of this entry subtracted the histogram bin's lower edge (48) and was 5 ns
  higher. No firmware API changed. See [SCMI preemption evidence](evidence/scmi-preempt.md).
