//! Review #6: safe code cannot build a second UART0 logger outside the generated `rp1::log`.
//! Review 4 #3: `Clocks` cannot be forged, and its proc1 handoff needs the proc1 token.
//! Sharing T7: UART, I2C and SPI pins outside the bank-0 pin table do not compile.
#[test]
fn logger_needs_log_ownership() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/pass/slot_uart_half.rs");
    tests.compile_fail("tests/ui/*.rs");
}

/// The dead-man is public only with `unstable-deadman` (a lab gate, outside the 1.0 freeze).
#[cfg(not(feature = "unstable-deadman"))]
#[test]
fn dead_man_is_not_in_the_default_api() {
    trybuild::TestCases::new().compile_fail("tests/ui_default/*.rs");
}

/// The safety outputs against the code rp1-build generates for one declaration
/// (`tests/safety_generated.inc`): `Safe` lends no `&mut T` and has no way back to `T`
/// (design §5.2), `p.safety` takes exactly the declared outputs, the generated-code entries are
/// unsafe, and the `Safe` moves into a slot of its core for an interrupt.
#[cfg(feature = "safety")]
#[test]
fn safety_outputs_are_the_declared_ones() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/pass_safety/*.rs");
    tests.compile_fail("tests/ui_safety/*.rs");
}

/// The lab's MMIO entry of the safety outputs is unsafe as well (`test-hooks`).
#[cfg(all(feature = "safety", feature = "test-hooks"))]
#[test]
fn safety_lab_entries_are_unsafe() {
    trybuild::TestCases::new().compile_fail("tests/ui_safety_hooks/*.rs");
}
