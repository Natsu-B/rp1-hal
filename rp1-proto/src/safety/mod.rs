//! Safety outputs: the rules shared by RP1 and Linux (v1.0 design §3.4, §5).
//!
//! Unstable: nothing places or wires these words yet, and they are not part of the frozen wire.
pub mod lease;
#[cfg(test)]
pub(crate) mod tests;
