//! trybuild: #[interrupt] contract, #[shared] safety and #[resident] placement.
#[test]
fn interrupt_contracts_and_shared_safety() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/*.rs");
    tests.pass("tests/pass/*.rs");
}
