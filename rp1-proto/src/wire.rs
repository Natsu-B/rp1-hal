//! Wire identifiers of this tree, in one place (protocol.md §1).
//!
//! The identifiers are crate-private: the modules that encode each one publish it under their
//! own name. Only the layout floors and the budget base are public, because `rp1-build` and
//! `cargo-rp1` need them; they are workspace implementation details, not a stable API. A value
//! here changes only together with the layout it names; the tests below pin the released
//! values as literals, independently of these constants.

/// ELF note type of the firmware NOTE envelope ([`crate::note::ELF_TYPE`]).
pub(crate) const NOTE_ELF_TYPE: u32 = 0x5250_3103;
/// NOTE descriptor version ([`crate::note::VERSION`]). The DT `rp1,abi` property is derived
/// from it, so it has no constant of its own.
pub(crate) const NOTE_VERSION: u16 = 3;
/// Version in the status `ABI` word ([`crate::status::ABI_VERSION`]).
pub(crate) const STATUS_ABI_VERSION: u16 = 3;
/// DDR region header version (`shm::header`).
pub(crate) const SHM_HEADER_VERSION: u32 = 2;
/// Link-wake ABI in the `LINK_WAKE` record and mailbox ([`crate::wake::ABI`]).
pub(crate) const LINK_WAKE_ABI: u16 = 1;

/// First link-page offset a declared region may take when the image has link wake: the end
/// of the wake mailbox. Workspace implementation detail (`rp1-build`).
#[doc(hidden)]
pub const REGION_START_WAKE: usize = crate::wake::mailbox::END;
/// First link-page offset without link wake: the end of the status words. A NOTE of this
/// shape carries no `SHM_REGION`, but `SHM_AREA.sram_end` is bounded by it. Workspace
/// implementation detail (`rp1-build`).
#[doc(hidden)]
pub const REGION_START_STATUS_ONLY: usize = crate::status::END;
/// Base of the `link_page` budget quantity: bytes from here to the end of the last nonempty
/// SRAM region. Independent of the allocation floors above. Workspace implementation detail
/// (`cargo-rp1`).
#[doc(hidden)]
pub const LINK_PAGE_BASE: usize = 0x100;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{note, status, wake};

    /// The released wire-3 values, as literals.
    #[test]
    fn wire3_identifiers_are_pinned() {
        assert_eq!(NOTE_ELF_TYPE, 0x5250_3103_u32);
        assert_eq!(NOTE_VERSION, 3_u16);
        assert_eq!(STATUS_ABI_VERSION, 3_u16);
        assert_eq!(SHM_HEADER_VERSION, 2_u32);
        assert_eq!(LINK_WAKE_ABI, 1_u16);
    }

    #[test]
    fn module_names_are_the_wire_constants() {
        assert_eq!(note::ELF_TYPE, NOTE_ELF_TYPE);
        assert_eq!(note::VERSION, NOTE_VERSION);
        assert_eq!(status::ABI_VERSION, STATUS_ABI_VERSION);
        assert_eq!(status::ABI_VALUE, u32::from_le_bytes([b'R', b'L', 3, 0]));
        assert_eq!(wake::ABI, LINK_WAKE_ABI);
    }

    #[test]
    fn wire3_layout_floors_are_pinned() {
        assert_eq!(REGION_START_WAKE, 0x100);
        assert_eq!(REGION_START_STATUS_ONLY, 0xc0);
        assert_eq!(LINK_PAGE_BASE, 0x100);
    }
}
