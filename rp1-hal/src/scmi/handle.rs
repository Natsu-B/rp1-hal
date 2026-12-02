//! The handles of the running SCMI service, one per core that has a part in it.
use super::{
    irq::{self, Priority, Proc0Line},
    proc1::Proc1Line,
};
use crate::platform::ScmiNotReady;
use core::marker::PhantomData;
use rp1_rt::interrupt::{ContextError, ThreadGuard};

/// The running SCMI server, held by the core that serves it, which the declaration names
/// (`services.scmi.core`): proc0's IRQ57, from [`crate::platform::System::scmi`], or proc1's
/// IO_BANK1 line, from the generated `Proc1Resources::scmi`. Not `Send`, so it stays in that
/// core's thread mode.
pub struct Scmi<C> {
    _core: PhantomData<(C, *mut ())>,
}

impl Scmi<rp1_rt::Proc0> {
    /// Called by [`crate::platform::Prepared::start`] once IRQ57 serves.
    pub(crate) const fn serving() -> Self {
        Self { _core: PhantomData }
    }

    /// Snapshot IRQ57's counters with SCMI masked.
    pub fn stats(&self) -> irq::ScmiStats {
        irq::stats::<Proc0Line>()
    }

    /// Run bounded proc0 thread work with SCMI delivery deferred.
    ///
    /// Include the device wait and its latency-sensitive continuation in the closure.
    /// Limit each scope to 2.1 ms elapsed and allow at least 100 µs with IRQ57
    /// eligible between scopes. In any 10 ms, spend at most 2.5 ms combined with
    /// IRQ57 blocked by deferral, masks or higher-priority work. This budgets up
    /// to 5 ms for a reply against the Linux mailbox timeout of 30 ms. The caller
    /// budgets its workload.
    /// Keep waits that depend on Linux outside the scope.
    ///
    /// Requires unmasked thread mode. A terminal panic or fault inside the closure
    /// leaves SCMI disabled until reload.
    pub fn deferred<T>(&self, f: impl FnOnce() -> T) -> Result<T, ContextError> {
        ThreadGuard::new()?;
        Ok(irq::defer::<Proc0Line, T>(f))
    }
}

impl Scmi<rp1_rt::Proc1> {
    /// Starts the server on proc1's IO_BANK1 line, the line proc0's relay forces, at
    /// `priority`, with proc1's waits bounded by `wait` ([`super::proc1`]): waits in WFE until
    /// proc0's `prepare` has quiesced the endpoint, then, on a cold start, checks the line
    /// (refused with [`ScmiNotReady::RelayLineBusy`] if bank 1's `PROC1_INTE` is set or a force
    /// other than the relay's is up, which proc0's `start` reports in turn). After reporting
    /// ready it waits for Go before clearing the channel, installing the server with zero votes,
    /// publishing Serving and enabling the line. It reports the IRQ armed before proc0 attempts
    /// the link. Abort or a missing decision returns [`ScmiNotReady::Platform`] or
    /// [`ScmiNotReady::Timeout`], respectively.
    ///
    /// # Safety
    /// Only the generated `Proc1Resources::new` of an image whose declaration names proc1 as
    /// the SCMI serving core calls it, once, before proc1's `main`: the vectors of that image
    /// hold the relay and this server.
    #[doc(hidden)]
    pub unsafe fn __start(
        priority: Priority,
        wait: &mut crate::timer::WaitTimer,
    ) -> Result<Self, ScmiNotReady> {
        super::proc1::start(&mut irq::Mmio, wait, &super::proc1::HANDSHAKE, priority)?;
        Ok(Self { _core: PhantomData })
    }

    /// Snapshot the counters of proc1's server with SCMI masked.
    pub fn stats(&self) -> irq::ScmiStats {
        irq::stats::<Proc1Line>()
    }

    /// Run bounded proc1 thread work with SCMI delivery deferred: the server's line is masked
    /// and requests wait in the relay's force. The budget of [`Scmi::<Proc0>::deferred`]
    /// applies to proc1 on its own; a request held on both cores waits for the two in series.
    pub fn deferred<T>(&self, f: impl FnOnce() -> T) -> Result<T, ContextError> {
        ThreadGuard::new()?;
        Ok(irq::defer::<Proc1Line, T>(f))
    }
}

/// proc0's relay of SCMI requests to the server on proc1, from
/// [`crate::platform::System::scmi`] when the declaration names proc1 as the serving core. Not
/// `Send`.
pub struct ScmiRelay {
    _proc0: PhantomData<*mut ()>,
}

impl ScmiRelay {
    /// Called by [`crate::platform::Prepared::start`] once IRQ57 relays.
    pub(crate) const fn relaying() -> Self {
        Self {
            _proc0: PhantomData,
        }
    }

    /// Requests relayed to proc1 since `start`, wrapping at 2^24, read with SCMI masked.
    pub fn relays(&self) -> u32 {
        super::relay::relays()
    }

    /// Whether the relay quarantined itself (16 empty IRQ57 entries in a row).
    pub fn state(&self) -> super::RelayState {
        super::relay::state()
    }

    /// Run bounded proc0 thread work with the relay deferred: IRQ57 is masked and requests
    /// wait in the mailbox. Same rules and budget as [`Scmi::<Proc0>::deferred`]; the request
    /// then also passes proc1's own holds.
    pub fn deferred<T>(&self, f: impl FnOnce() -> T) -> Result<T, ContextError> {
        ThreadGuard::new()?;
        Ok(irq::defer::<Proc0Line, T>(f))
    }
}
