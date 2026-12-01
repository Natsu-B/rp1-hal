//! Safety outputs: the rules shared by RP1 and Linux (v1.0 design §3.4, §5).
//!
//! Unstable: nothing places or wires these words yet, and they are not part of the frozen wire.

/// A rule that a host test switches off to show that the model catches its absence.
#[cfg(test)]
macro_rules! mutant {
    ($name:ident) => {
        crate::safety::tests::mutation::active(crate::safety::tests::mutation::Mutation::$name)
    };
}
#[cfg(not(test))]
macro_rules! mutant {
    ($name:ident) => {
        false
    };
}

pub mod gate;
pub mod lease;
#[cfg(test)]
pub(crate) mod tests;
