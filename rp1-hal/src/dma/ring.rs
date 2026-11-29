//! Explicit opt-in to the lab's outbound ordering experiment.

use super::{BusAddr, Channel, Error, Gate, Lease, POLLING, Pool, RawTransfer, State, start_block};
use crate::{
    linux_blocks::Mmio,
    scmi::Registers,
    timer::{Deadline, Duration},
};
use core::mem::ManuallyDrop;

const TIMEOUT: Duration = Duration::millis(10);

/// A ring copy engine with its own quarantinable SRAM scratch slot.
pub struct ExperimentalRingDma<'a, const N: u8, G = ()> {
    channel: &'a mut Channel<N, G>,
    scratch: &'a Pool<1>,
}

impl<const N: u8, G: Gate> Channel<N, G> {
    /// Select the experimental, polling ring adapter. The scratch slot must be 16-byte
    /// aligned and fit a batch plus 15 bytes.
    ///
    /// # Safety
    /// The caller must establish the current outbound mapping and keep it pinned for the
    /// complete DMA lifetime, including across an error. The DMA completion ordering point
    /// must precede later CPU publications to this ring mapping. On error, its destination
    /// requires an external drain before reuse or reattachment. See the HYP in docs/dma.md.
    pub unsafe fn experimental_ring_dma<'a>(
        &'a mut self,
        scratch: &'a Pool<1>,
    ) -> ExperimentalRingDma<'a, N, G> {
        ExperimentalRingDma {
            channel: self,
            scratch,
        }
    }
}

fn window(address: usize, len: usize) -> Result<BusAddr, Error> {
    let end = address.checked_add(len).ok_or(Error::NotDmaVisible)?;
    if address < 0x8000_0000 || end > 0xc000_0000 {
        return Err(Error::NotDmaVisible);
    }
    BusAddr::from_proc(address)
}

fn stage<'a>(pool: &'a Pool<1>, src: &[u8]) -> Result<Lease<'a>, Error> {
    // Preserve the original stage alignment, including the second block of a wrap.
    let offset = src.as_ptr() as usize & 15;
    let mut scratch = pool.lease(0, offset + src.len())?;
    let base = scratch.address()?.0;
    if base & 15 != 0 {
        return Err(Error::Invalid);
    }
    scratch.set_range(offset, src.len())?;
    scratch.as_mut_slice().copy_from_slice(src);
    Ok(scratch)
}

// SAFETY: the constructor requires the outbound lifetime and ordering proofs. DMA reads only
// the private scratch slot, which is quarantined if the local engine's stop is uncertain.
unsafe impl<const N: u8, G: Gate> rp1_proto::shm::SlotCopy for ExperimentalRingDma<'_, N, G> {
    type Error = Error;

    // Keep admission and staging in shared SRAM. The channel setup and status reads
    // still use ISRAM, alongside the ring publisher.
    #[inline(never)]
    #[cfg_attr(
        all(target_arch = "arm", target_os = "none"),
        unsafe(link_section = ".text.rp1_cold")
    )]
    unsafe fn copy_to_remote(&mut self, src: &[u8], dst: *mut u8) -> Result<(), Error> {
        self.channel.gate.check()?;
        rp1_rt::interrupt::ThreadGuard::new().map_err(crate::timer::Error::from)?;
        let destination = window(dst as usize, src.len())?;
        let scratch = stage(self.scratch, src)?;
        let end = Deadline::after(TIMEOUT)?;
        copy_scratch(
            &mut Mmio,
            N,
            &mut self.channel.state,
            scratch,
            destination,
            end,
        )
    }
}

pub(super) fn copy_scratch(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
    scratch: Lease<'_>,
    destination: BusAddr,
    end: Deadline,
) -> Result<(), Error> {
    let source = scratch.address()?;
    let len = scratch.len();
    // Hold the claim even on unwind after enable.
    let mut scratch = ManuallyDrop::new(scratch);
    let started = start_block::<POLLING>(io, n, state, source, destination, len);
    let result = match started {
        Ok(()) => RawTransfer::<POLLING>::new(n, state).wait_accepted(io, end),
        Err(error) => Err(error),
    };
    if started.is_err() || *state == State::Idle {
        // SAFETY: the block never started, or the engine retired its use of SRAM.
        unsafe { ManuallyDrop::drop(&mut scratch) };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_requires_the_whole_range_to_be_in_one_window() {
        assert_eq!(window(0x8000_0000, 4), Ok(BusAddr(BusAddr::ATU)));
        for (start, len) in [(0x2000_0000, 64), (0xbfff_fff0, 32), (usize::MAX, 1)] {
            assert_eq!(window(start, len), Err(Error::NotDmaVisible));
        }
    }
}
