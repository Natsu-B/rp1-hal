//! Decision B: the lab's MMIO entry (`test-hooks`) is an `unsafe fn` too.
include!("../safety_generated.inc");

fn from_safe_code() {
    rp1_hal::safety::probe::force(&rp1::safety::TABLE);
}

fn main() {}
