//! Wire identifiers of this tree, in one place (protocol.md §1).
//!
//! The modules that encode each identifier re-export it under their own name. A value here
//! changes only together with the layout it names; `tests/wire3_pin.rs` pins the released
//! values independently of these constants.

/// ELF note type of the firmware NOTE envelope ([`crate::note::ELF_TYPE`]).
pub const NOTE_ELF_TYPE: u32 = 0x5250_3103;
/// NOTE descriptor version ([`crate::note::VERSION`]). The DT `rp1,abi` property is derived
/// from it, so it has no constant of its own.
pub const NOTE_VERSION: u16 = 3;
/// Version in the status `ABI` word ([`crate::status::ABI_VERSION`]).
pub const STATUS_ABI_VERSION: u16 = 3;
/// DDR region header version (`shm::header`).
pub const SHM_HEADER_VERSION: u32 = 2;
/// Link-wake ABI in the `LINK_WAKE` record and mailbox ([`crate::wake::ABI`]).
pub const LINK_WAKE_ABI: u16 = 1;

/// First link-page offset a declared region may take when the image has link wake: the end
/// of the wake mailbox.
pub const REGION_START_WAKE: usize = crate::wake::mailbox::END;
/// First link-page offset without link wake: the end of the status words. A NOTE of this
/// shape carries no `SHM_REGION`, but `SHM_AREA.sram_end` is bounded by it.
pub const REGION_START_STATUS_ONLY: usize = crate::status::END;
/// Base of the `link_page` budget quantity: bytes from here to the end of the last nonempty
/// SRAM region. Independent of the allocation floors above.
pub const LINK_PAGE_BASE: usize = 0x100;
