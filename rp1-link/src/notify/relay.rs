use super::{VectorError, VectorOwner};

/// Relays the cores' terminal states (panic, fault, stop) to Linux from the vector owner's
/// service loop.
///
/// Built from the generated `host_irq` resource ([`VectorOwner`]) of the core that declares
/// `host_irq = true`. Call [`relay`](Self::relay) on the first loop iteration after startup and
/// then once per iteration, after serving the endpoints and before deciding whether to sleep, so
/// it runs on iterations that return [`Progress::More`](crate::Progress::More) as well:
///
/// ```ignore
/// use rp1_link::{Progress, notify::{TerminalRelay, VectorOwner}};
///
/// #[rp1_rt::isram]
/// fn serve(link: rp1::link::Proc1Link, host_irq: VectorOwner) -> ! {
///     let mut ping = link.ping;
///     let mut terminals = TerminalRelay::new(host_irq);
///     loop {
///         // At most 8 requests per iteration; Idle means the ring is armed for the next doorbell.
///         let progress = ping.serve(8, |value| value).unwrap();
///         terminals.relay(|error| {
///             let _ = log!("terminal IRQ failed: {error:?}\n");
///         });
///         if progress == Progress::Idle {
///             rp1_rt::wait_for_event();
///         }
///     }
/// }
/// ```
///
/// `examples/dual-core` in the repository is the complete firmware. A loop that also checks or
/// pulses the vector itself reaches the owner through [`owner_mut`](Self::owner_mut).
pub struct TerminalRelay {
    owner: VectorOwner,
    failures: u32,
}

impl TerminalRelay {
    pub fn new(owner: VectorOwner) -> Self {
        Self { owner, failures: 0 }
    }

    /// Relay newly published terminal states with [`VectorOwner::pulse_terminals`], counting
    /// failures ([`failures`](Self::failures)). A failed pulse leaves its terminal eligible for
    /// the next call. `first_failure` runs on the first failure of this relay, and never again.
    /// Requires live PCIe (the platform started and the link enabled); without it the pulse
    /// fails and is counted. The call is out of line and outside ISRAM.
    #[rp1_rt::cold]
    pub fn relay(&mut self, first_failure: impl FnOnce(VectorError)) {
        let result = self.owner.pulse_terminals();
        self.count(result, first_failure);
    }

    /// Failed [`relay`](Self::relay) calls so far, saturating.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The wrapped owner, for [`VectorOwner::ready`] or [`VectorOwner::pulse`] in a loop that
    /// also relays terminal states.
    pub fn owner_mut(&mut self) -> &mut VectorOwner {
        &mut self.owner
    }

    fn count(
        &mut self,
        result: Result<bool, VectorError>,
        first_failure: impl FnOnce(VectorError),
    ) {
        if let Err(error) = result {
            let first = self.failures == 0;
            self.failures = self.failures.saturating_add(1);
            if first {
                first_failure(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{MSIX_CFG, MSIX_CFG_CLR, MSIX_CFG_SET};
    use rp1_proto::status::CoreState;
    use rp1_rt::status::Terminal;
    use std::vec::Vec;

    #[test]
    fn reports_only_the_first_failure_and_counts_all() {
        use crate::mmio::fake;
        fake::alias(MSIX_CFG_CLR, MSIX_CFG, false);
        let mut terminals = TerminalRelay::new(unsafe { VectorOwner::__new() });
        let terminal = |core| {
            (core == 1).then_some(Terminal {
                epoch: 1,
                state: CoreState::Panicked,
                reason: 0,
            })
        };
        let mut reported = Vec::new();
        let relay = |terminals: &mut TerminalRelay, reported: &mut Vec<VectorError>| {
            let result = terminals.owner.pulse_observed_terminals(terminal);
            terminals.count(result, |error| reported.push(error));
        };

        // TEST never rises: every attempt fails.
        relay(&mut terminals, &mut reported);
        relay(&mut terminals, &mut reported);
        assert_eq!(reported, [VectorError::TestStuck]);
        assert_eq!(terminals.failures(), 2);

        // The terminal stayed eligible; the next successful pulse relays it.
        fake::alias(MSIX_CFG_SET, MSIX_CFG, true);
        relay(&mut terminals, &mut reported);
        assert_eq!(terminals.owner.terminal_epochs, [0, 1]);
        // Nothing new to relay: no pulse, so no failure even with TEST stuck.
        fake::alias(MSIX_CFG_SET, MSIX_CFG, false);
        relay(&mut terminals, &mut reported);
        assert_eq!(terminals.failures(), 2);
        assert_eq!(reported, [VectorError::TestStuck]);

        terminals.failures = u32::MAX;
        terminals.count(Err(VectorError::SourceHigh), |_| panic!("reported twice"));
        assert_eq!(terminals.failures(), u32::MAX);
    }
}
