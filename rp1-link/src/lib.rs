//! Firmware-side transport between RP1 and Linux.
//!
//! The generated `rp1::link` module attaches the declared endpoints: [`RingTx`], [`RingRx`],
//! [`Channel`], [`Server`] and [`Block`]. A ring's notification ([`notify`]) is part of its type, so `send*` /
//! `flush` wake Linux by themselves and a doorbell-notified [`RingRx::drain`] re-arms itself.

#![no_std]

#[cfg(test)]
extern crate std;

mod channel;
mod mmio;
pub mod notify;
mod ring;
mod rpc;
mod wait;

#[doc(hidden)]
pub mod generated;

pub use channel::Channel;
pub use ring::{RingRx, RingTx};
pub use rp1_hal::platform::{EnableError, StartupEnableError};
pub use rp1_proto::{
    Message,
    shm::{Block, BlockReader, BlockWriter, Error, Overflow, Progress},
};
pub use rpc::Server;
pub use wait::{WaitError, Waitable, wait_any};

/// Failure to attach the owning core's shared-memory endpoints.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenError<Init> {
    /// Linux has yet to request publication or the reservation is still being initialized.
    NotReady(Init),
    /// PERSTn took the window away, seen by the status check or by an endpoint while it
    /// attached. Reload RP1 to recover.
    LinkLost,
    /// The startup owner committed this rejection, including its request deadline. The token
    /// is spent.
    Rejected(rp1_proto::wake::StartupError),
    /// `SHM_STATUS` holds a value this build does not know: proc0 runs another build of the
    /// link. The token is spent.
    UnknownStatus(u32),
    /// An endpoint did not attach (see [`Error`]; never [`Error::LinkLost`], which is
    /// [`Self::LinkLost`]). The token is spent.
    Attach(Error),
}

/// Failure while waiting for startup and attaching the endpoints.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenUntilError {
    Open(OpenError<core::convert::Infallible>),
    /// Proc0 entered a terminal state before publishing a startup result. A rejection proc0
    /// committed before it stopped is reported as `Open(OpenError::Rejected(..))` instead.
    Proc0Down {
        state: rp1_proto::status::CoreState,
        reason: u32,
    },
    Wait(rp1_hal::timer::Error),
}

/// Drain posted DDR writes while the published window is Ready.
///
/// Call before exposing a response in SRAM or pulsing an interrupt for DDR data. When the
/// window is pending or lost, this returns without reading the aperture. As with an attached
/// endpoint, PERSTn can race access; the mapping belongs to the current cold boot.
#[inline]
pub fn flush_window() {
    if generated::read_status() == rp1_proto::link::SHM_READY {
        unsafe { generated::flush_mapped_window() };
    }
}

/// Drain posted writes through the window that the lab probe
/// mapped before Ready.
///
/// # Safety
/// The probe must have mapped the window in this cold boot.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
#[inline]
pub unsafe fn __flush_probe_window() {
    unsafe { generated::flush_mapped_window() };
}
