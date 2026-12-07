//! PIO and DMA registers that the drivers keep private, for probes that read their state.
//!
//! The addresses are the PAC's block base plus fixed offsets, computed with plain arithmetic
//! so that a measured path pays no bounds check. The tests compare each offset with the PAC's
//! own register block layout.
use rp1_hal::pac::{
    PIO_M3,
    dw_axi_dmac::{BASE, CHANNEL_BASE, CHANNEL_STRIDE},
};

const FDEBUG: usize = 0x08;
const FLEVEL: usize = 0x0c;
const FLEVEL2: usize = 0x10;
const SM_DMATX: usize = 0xe4;
const SM_DMARX: usize = 0xe8;
const SM_STRIDE: usize = 0x20;

fn pio() -> usize {
    PIO_M3::PTR as usize
}

/// FDEBUG: the sticky FIFO stall and overflow flags.
pub fn pio_fdebug() -> usize {
    pio() + FDEBUG
}

/// FLEVEL: four bits per FIFO, TX then RX, for each state machine.
pub fn pio_flevel() -> usize {
    pio() + FLEVEL
}

/// FLEVEL2: the extra FIFO level bits of the joined FIFOs.
pub fn pio_flevel2() -> usize {
    pio() + FLEVEL2
}

/// The DREQ control of state machine `sm` (0 to 3) for its TX (`rx == false`) or RX FIFO.
pub fn pio_dreq_ctrl(sm: u8, rx: bool) -> usize {
    pio() + SM_DMATX + usize::from(sm) * SM_STRIDE + usize::from(rx) * (SM_DMARX - SM_DMATX)
}

/// A DMA channel register at `offset` in channel `C`'s block.
pub fn dma_reg<const C: u8>(offset: usize) -> usize {
    BASE + CHANNEL_BASE + usize::from(C) * CHANNEL_STRIDE + offset
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::{mem::MaybeUninit, ptr::from_ref};
    use rp1_hal::pac::generated::pio_m3::RegisterBlock;

    #[test]
    fn offsets_match_the_pac_layout() {
        // All-zero register cells are valid values; nothing reads them.
        let block = MaybeUninit::<RegisterBlock>::zeroed();
        let block = unsafe { block.assume_init_ref() };
        let base = from_ref(block) as usize;
        let at = |register: usize| register - base;
        assert_eq!(at(from_ref(block.fdebug()) as usize), FDEBUG);
        assert_eq!(at(from_ref(block.flevel()) as usize), FLEVEL);
        assert_eq!(at(from_ref(block.flevel2()) as usize), FLEVEL2);
        for sm in 0..4u8 {
            let tx = pio_dreq_ctrl(sm, false) - pio();
            let rx = pio_dreq_ctrl(sm, true) - pio();
            assert_eq!(at(from_ref(block.sm_dmatx(sm.into())) as usize), tx);
            assert_eq!(at(from_ref(block.sm_dmarx(sm.into())) as usize), rx);
        }
    }
}
