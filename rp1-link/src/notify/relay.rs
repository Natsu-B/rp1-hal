use super::{VectorError, VectorOwner};

/// Relays the cores' terminal states (panic, fault, stop) to Linux from a service loop.
///
/// Built from the generated `host_irq` resource ([`VectorOwner`]). Call [`relay`](Self::relay)
/// once per wakeup, before sleeping:
///
/// ```ignore
/// let mut terminals = TerminalRelay::new(p.host_irq);
/// loop {
///     // ... serve the endpoints ...
///     terminals.relay(|error| {
///         let _ = log!("terminal IRQ failed: {error:?}\n");
///     });
///     // ... sleep when idle ...
/// }
/// ```
pub struct TerminalRelay {
    owner: VectorOwner,
    failures: u32,
}

impl TerminalRelay {
    pub fn new(owner: VectorOwner) -> Self {
        Self { owner, failures: 0 }
    }

    /// [`VectorOwner::pulse_terminals`], counting failures ([`failures`](Self::failures)). A
    /// failed pulse leaves its terminal eligible for the next call. `first_failure` runs on the
    /// first failure of this relay, and never again. The call is out of line and outside ISRAM.
    #[rp1_rt::cold]
    pub fn relay(&mut self, first_failure: impl FnOnce(VectorError)) {
        let result = self.owner.pulse_terminals();
        self.count(result, first_failure);
    }

    /// Failed [`relay`](Self::relay) calls so far, saturating.
    pub fn failures(&self) -> u32 {
        self.failures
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
