# API stability at 1.0

## What 1.0 covers (DOC)

- The documented public APIs of `rp1-hal`, `rp1-rt`, `rp1-link`, `rp1-proto` and
  `rp1-linux`, and the attribute macros of `rp1-macros`.
- The documented [Cargo metadata declaration keys](declaration-and-note.md)
  under `package.metadata.rp1`.
- The `cargo rp1` subcommands and options that [the build guide](build.md)
  documents as implemented, and the keys in [budgets.toml](../budgets.toml).

The [freeze inventory](#freeze-inventory-doc) lists these surfaces one by one.

## Outside the promise (DOC)

- Any item whose name starts with `__`, any `#[doc(hidden)]` item, and the
  generated bridge between `rp1-macros`, `rp1-build`, `rp1-rt` and `rp1-hal`.
- The Rust items of `rp1-capi`.
- The library APIs of `rp1-build`, `rp1-dt`, `rp1-regdb` and `cargo-rp1`, and
  `rp1-pac` internals beyond register access.
- Anything behind a `test-hooks*` feature and everything under `lab/`.
- Anything behind a feature named `unstable-*`: `unstable-latest` and `unstable-safety` in
  `rp1-proto`, `unstable-deadman` in `rp1-hal`. The `safety` feature of `rp1-hal` turns on
  `unstable-safety`. Use the items through `rp1_hal::safety`; `rp1_proto::safety` stays unstable.
- `rp1_link::generated`, `rp1_hal::cold`, `rp1_hal::linux_blocks`, and the server and clock-table
  items of `rp1_hal::scmi`. In `rp1_hal::scmi`, the promise covers `Scmi`, `ScmiRelay`,
  `ScmiState`, `ScmiStats`, `scmi_state` and `RelayState` only.
- The Rust items of `rp1-pinmux`.
- The text of error messages, logs and `cargo rp1` output, and the generated file names and
  contents that the build guide does not document.

## Freeze inventory (DOC)

Nothing here is frozen before 1.0. The wire part freezes with the frozen layout of wire 4, which
main does not have yet.

### Wire

After the freeze, changing any of these needs a new wire version:

- The link page: word offsets and meanings, the ABI word `(layout << 8) | 4`, status words, the
  startup request and owner words, wake mailboxes and the ticket rules.
- Shared memory: the DDR header, ring slots and control words, block layout and the order of
  publication, acknowledgement and notification ([protocol.md](protocol.md)).
- The rule for reserved words: write 0, and ignore the value read where the layout says so.
- The Linux ownership rules: the lock bytes of `rp1:link` (0, 1, 3 and 16 + i for region i) and the
  owner words. The words of the region bytes are reserved for the holder of the byte and are never
  written in 1.0, so 0 says nothing about an earlier owner.
- The NOTE header, record kinds, record layouts and which records are mandatory
  ([declaration-and-note.md](declaration-and-note.md) §2), and the algorithm of a message's type id.
- The names and ranges of the UIO nodes, the region names they reserve, and the properties of the
  firmware's DT node that Linux or the loader reads.
- The bundle header and the `rp1.bundle=` token, and the words the loader hands to the firmware.

Constants for reserved values are not a promise that a feature exists.

### Rust API by crate

| Crate | Covered |
|---|---|
| `rp1-hal` | Documented items of `adc`, `clocks`, `dma`, `gpio`, `i2c`, `logging`, `pio`, `platform`, `pwm`, `safety`, `spi`, `systick`, `timer` and `uart`; the `scmi` items above; register access through `pac` |
| `rp1-rt` | Attribute macros, `interrupt`, `status`, `sync`, `SharedSafe` |
| `rp1-link` | `Channel`, `RingRx`, `RingTx`, `Server`, `wait_any` with its traits and errors, `notify`, the re-exports from `rp1-proto` |
| `rp1-proto` | `Message`, `messages!`, `messages::Messages`, `messages::Export`, `bundle`, `note`, `shm`, `status`, `wake`, `wire` and the constant modules, without the unstable features |
| `rp1-linux` | `Firmware`, the endpoints, `WaitSet`, `Monitor`, the status and error types |
| `rp1-macros` | The attributes and derives, through the crates that re-export them |

The names in the generated `rp1` module (per-core resources, `link`, `platform`, `log`, `safety`)
and the declaration keys that produce them are covered. How the generated code calls the crates is not.

### Command line and budgets

| Command | Options |
|---|---|
| `cargo rp1 build` | the arguments passed to Cargo |
| `cargo rp1 check` | `--dtb`, `--allow-boot-disable`, `--require-link-wake`, `--require-note-version`, `--require-source`, `--hot-exits`, `--hot-indirect`, `--hot-candidates`, `--handlers-outside-isram`, `--budget` |
| `cargo rp1 bundle` | `--kernel`, `--initramfs`, `--loader`, `--cmdline`, `--config-extra`, `--out` |
| `cargo rp1 isram-plan` | `--out` |
| `cargo rp1 c-header` | `--types`, `--features`, `--no-default-features` |

Budget keys: `package`, `declaration_sha256`, `owns`, `image`, `isram`, `dsram`, `link_page`,
`resident_calls`, `resident_reach`, `hot_exits`, `hot_indirect`, `hot_candidates` and
`handlers_outside_isram`. A check may start to refuse an image that it accepted by mistake.

### Enums

Enums marked `#[non_exhaustive]` may gain variants in minor releases. Include
a wildcard arm when matching them and treat unfamiliar failures as errors.

Policy: errors, refusals, states and events are `#[non_exhaustive]`. An enum stays exhaustive only
if its variants are all the outcomes of an operation or all the values of a hardware field.
"Undecided" marks an enum that does not follow the policy yet; it is settled before 1.0.

| Crate | `#[non_exhaustive]` | Exhaustive | Exhaustive, undecided |
|---|---|---|---|
| `rp1-hal` | Every `Error` and `*Error` enum; `gpio::Edge`, `i2c::Speed`, `i2c::target::Event`, `platform::ScmiNotReady`, `safety::State`, `safety::Reason`, `safety::Phase`, `safety::PinRegister`, `safety::Refused`, `scmi::RelayState` | `Try`, `gpio::Pull`, `gpio::DriveStrength`, `gpio::SlewRate`, `pio::InitialOutput`, `pio::ShiftDirection` | `gpio::Event`, `pio::Buffers`, `pio::MovStatus` |
| `rp1-rt` | `ContextError`, `LaunchError` | The marker enums without variants in `interrupt` | — |
| `rp1-link` | `OpenError`, `OpenUntilError`, `VectorError`, `WaitError` | — | — |
| `rp1-proto` | `note::Error`, `note::Route`, `bundle::Error`, `shm::Error`, `shm::HeaderError`, `PcieState`, `ScmiState`, `CoreState`, `wake::SessionError` | `shm::Progress` | `BlockId`, `note::ShmKind`, `note::Writer`, `shm::Overflow`, `wake::StartupError` |
| `rp1-linux` | `Error`, `PairFault`, `Protocol`, `PeerDown`, `ShmState`, `Health` | — | `Wait`, `WaitState` |

## C ABI

**DOC.** `rp1-capi` is not covered yet. The functions, types and `RP1_E_*` values of
[rp1.h](c-client.md) may change until the first release that ships a versioned shared library.
The text of `rp1_last_error` is never covered.

The [generated C11 header](c-client.md#generate-message-declarations) describes message
layouts, type IDs and descriptors. Its formatting and internal typedef names are outside
the promise. The C library supports only `uint32_t` requests and replies.

## Wire and toolchain

**DOC.** The wire format freezes at wire 4. It is not frozen yet.

**STATIC.** [rust-toolchain.toml](../rust-toolchain.toml) pins Rust 1.99.1
with rustfmt, Clippy, rust-src, `thumbv7m-none-eabi` and
`aarch64-unknown-none-softfloat`. The [workspace manifest](../Cargo.toml)
sets `rust-version = "1.88"`. Only `rp1-pinmux` inherits it. The minimum
supported Rust version for the 1.0 APIs is **to be decided before 1.0**.
