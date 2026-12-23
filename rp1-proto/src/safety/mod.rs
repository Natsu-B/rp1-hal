//! Safety outputs: the rules shared by RP1 and Linux (docs/protocol.md §10–§11, docs/safety.md).
//!
//! Unstable. rp1-hal keeps the gate words and the watcher's `SAFE_STATE` / `TRIP_*` words in
//! RP1-only shared SRAM and runs them. With a lease the watcher also reads `LEASE` in the link
//! page and copies its own words there for Linux ([`lease::Word::offset`]).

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
