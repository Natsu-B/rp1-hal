//! Host tests of the safety rules: the exhaustive enumerator and what models share with it
//! (the mutation switch, the step-by-step replay of real code, the packing of states), and the
//! lease's unit tests and model.
extern crate std;

pub(crate) mod explore;
mod lease;
mod lease_model;
pub(crate) mod mutation;
pub(crate) mod pack;
pub(crate) mod replay;
