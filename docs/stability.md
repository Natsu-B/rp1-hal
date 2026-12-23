# API stability at 1.0

## What 1.0 covers (DOC)

- The documented public APIs of `rp1-hal`, `rp1-rt`, `rp1-link`, `rp1-proto` and
  `rp1-linux`, and the attribute macros of `rp1-macros`.
- The documented [Cargo metadata declaration keys](declaration-and-note.md)
  under `package.metadata.rp1`.
- The `cargo rp1` subcommands and options that [the build guide](build.md)
  documents as implemented, and the keys in [budgets.toml](../budgets.toml).

Enums marked `#[non_exhaustive]` may gain variants in minor releases. Include
a wildcard arm when matching them and treat unfamiliar failures as errors.

## Outside the promise (DOC)

- Any item whose name starts with `__`, any `#[doc(hidden)]` item, and the
  generated bridge between `rp1-macros`, `rp1-build`, `rp1-rt` and `rp1-hal`.
- The Rust items of `rp1-capi`.
- The library APIs of `rp1-build`, `rp1-dt`, `rp1-regdb` and `cargo-rp1`, and
  `rp1-pac` internals beyond register access.
- Anything behind `test-hooks` and everything under `lab/`.

## C ABI

**DOC.** `rp1-capi` is not covered yet. The functions, types and `RP1_E_*` values of
[rp1.h](c-client.md) may change until the first release that ships a versioned shared library.
The text of `rp1_last_error` is never covered.

## Wire and toolchain

**DOC.** The wire format freezes at wire 4. It is not frozen yet.

**STATIC.** [rust-toolchain.toml](../rust-toolchain.toml) pins Rust 1.99.1
with rustfmt, Clippy, rust-src, `thumbv7m-none-eabi` and
`aarch64-unknown-none-softfloat`. The [workspace manifest](../Cargo.toml)
sets `rust-version = "1.88"`. Only `rp1-pinmux` inherits it. The minimum
supported Rust version for the 1.0 APIs is **to be decided before 1.0**.
