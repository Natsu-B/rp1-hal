//! The handles of the running SCMI service, one per core that has a part in it.
use super::irq::{self, Proc0Line};
use core::marker::PhantomData;
use rp1_rt::interrupt::{ContextError, ThreadGuard};

/// The running SCMI server, held by the core that serves it: proc0's IRQ57, from
/// [`crate::platform::System::scmi`]; with the lab feature `unstable-scmi-proc1`, proc1's
/// IO_BANK1 line, from `Scmi::<Proc1>::__start`. Not `Send`, so it stays in that core's thread
/// mode.
pub struct Scmi<C> {
    _core: PhantomData<(C, *mut ())>,
}

impl Scmi<rp1_rt::Proc0> {
    /// Called by [`crate::platform::Prepared::start`] once IRQ57 serves.
    #[cfg_attr(feature = "unstable-scmi-proc1", allow(dead_code))]
    pub(crate) const fn serving() -> Self {
        Self { _core: PhantomData }
    }

    /// Snapshot IRQ57's counters with SCMI masked.
    pub fn stats(&self) -> irq::ScmiStats {
        irq::stats()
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

#[cfg(feature = "unstable-scmi-proc1")]
impl Scmi<rp1_rt::Proc1> {
    /// Starts the server on proc1's IO_BANK1 line, the line proc0's relay forces: waits in WFE
    /// until proc0's `prepare` has quiesced the endpoint, then, on a cold start, checks the
    /// line (refused with [`crate::platform::ScmiNotReady::RelayLineBusy`] if bank 1's
    /// `PROC1_INTE` is set or a force other than the relay's is up, which proc0's `start`
    /// reports in turn), clears the channel, installs the server with zero votes, enables the
    /// line and publishes `SCMI_READY`. A start in an epoch that already published it (an
    /// app-only restart of proc1) leaves the channel as it is; its votes and counters restart
    /// at zero because proc1's startup zeroes `.bss` (the reload must keep them).
    ///
    /// Lab only until the declaration exists (R2c), with rp1-hal's `test-hooks`: call it first in
    /// proc1's `main`, with interrupts unmasked. Linux sees RP1 only after it returned `Ok` and proc0's `start`
    /// enabled the relay.
    #[doc(hidden)]
    #[cfg(feature = "test-hooks")]
    pub fn __start(_core: &mut rp1_rt::Proc1) -> Result<Self, crate::platform::ScmiNotReady> {
        super::proc1::start(&mut irq::Mmio)?;
        Ok(Self { _core: PhantomData })
    }

    /// Snapshot the counters of proc1's server with SCMI masked.
    pub fn stats(&self) -> irq::ScmiStats {
        irq::stats()
    }

    /// Run bounded proc1 thread work with SCMI delivery deferred: the server's line is masked
    /// and requests wait in the relay's force. The budget of [`Scmi::<Proc0>::deferred`]
    /// applies to proc1 on its own; a request held on both cores waits for the two in series.
    pub fn deferred<T>(&self, f: impl FnOnce() -> T) -> Result<T, ContextError> {
        ThreadGuard::new()?;
        Ok(irq::defer::<super::proc1::Proc1Line, T>(f))
    }
}

/// proc0's relay of SCMI requests to the server on proc1 (lab feature `unstable-scmi-proc1`),
/// from [`crate::platform::System::scmi`]. Not `Send`.
#[cfg(feature = "unstable-scmi-proc1")]
pub struct ScmiRelay {
    _proc0: PhantomData<*mut ()>,
}

#[cfg(feature = "unstable-scmi-proc1")]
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
