//! Where a server learns of a request: an event bit it reads and acknowledges.
use super::{CHANNEL, PROC_EVENTS, PROC_EVENTS_CLR, Registers};

/// A request event. The server reads the channel only after [`Event::take`] returned true.
pub(crate) trait Event {
    /// Pending request event; acknowledges it.
    fn take(&mut self, r: &mut impl Registers) -> bool;
    /// Pending request event, left pending.
    fn pending(&mut self, r: &mut impl Registers) -> bool;
}

/// rp1-mailbox channel 0 in SYSCFG `PROC_EVENTS`, the bit Linux sets for each request.
pub(crate) struct ProcEvents;

impl Event for ProcEvents {
    fn take(&mut self, r: &mut impl Registers) -> bool {
        if !self.pending(r) {
            return false;
        }
        r.write(PROC_EVENTS_CLR, CHANNEL);
        true
    }
    fn pending(&mut self, r: &mut impl Registers) -> bool {
        r.read(PROC_EVENTS) & CHANNEL != 0
    }
}

/// The relay's force on proc1: IO_BANK1 `PROC1_INTF` bit 0, set by proc0's relay for each
/// request ([`super::relay`]). Acknowledged through the CLR alias before the server reads the
/// channel, so a force set after the acknowledgement enters again.
#[cfg(any(test, feature = "unstable-scmi-proc1"))]
pub(crate) struct RelayForce;

#[cfg(any(test, feature = "unstable-scmi-proc1"))]
impl Event for RelayForce {
    fn take(&mut self, r: &mut impl Registers) -> bool {
        if !self.pending(r) {
            return false;
        }
        r.write(super::relay::FORCE_CLR, super::relay::FORCE_BIT);
        true
    }
    fn pending(&mut self, r: &mut impl Registers) -> bool {
        r.read(super::relay::PROC1_INTF) & super::relay::FORCE_BIT != 0
    }
}
