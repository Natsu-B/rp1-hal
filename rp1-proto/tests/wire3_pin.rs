//! The released wire-3 identifiers, written as literals so that editing a constant in
//! `rp1_proto::wire` without a deliberate wire change fails here.
use rp1_proto::{note, status, wake, wire};

#[test]
fn wire3_identifiers_are_pinned() {
    assert_eq!(wire::NOTE_ELF_TYPE, 0x5250_3103_u32);
    assert_eq!(wire::NOTE_VERSION, 3_u16);
    assert_eq!(wire::STATUS_ABI_VERSION, 3_u16);
    assert_eq!(wire::SHM_HEADER_VERSION, 2_u32);
    assert_eq!(wire::LINK_WAKE_ABI, 1_u16);
}

#[test]
fn module_names_are_the_wire_constants() {
    assert_eq!(note::ELF_TYPE, wire::NOTE_ELF_TYPE);
    assert_eq!(note::VERSION, wire::NOTE_VERSION);
    assert_eq!(status::ABI_VERSION, wire::STATUS_ABI_VERSION);
    assert_eq!(status::ABI_VALUE, u32::from_le_bytes([b'R', b'L', 3, 0]));
    assert_eq!(wake::ABI, wire::LINK_WAKE_ABI);
}

#[test]
fn wire3_layout_floors_are_pinned() {
    assert_eq!(wire::REGION_START_WAKE, 0x100);
    assert_eq!(wire::REGION_START_STATUS_ONLY, 0xc0);
    assert_eq!(wire::LINK_PAGE_BASE, 0x100);
}
