//! Wire identifiers and link-page boundaries shared by generators and readers.

pub const LAYOUT: u8 = 3;

/// Layout zero is reserved for the frozen wire.
pub const fn version(layout: u8) -> u16 {
    (layout as u16) << 8 | 4
}

/// Decode a wire-4 version for diagnostics, without accepting another layout.
pub const fn layout(version: u16) -> Option<u8> {
    if version as u8 == 4 {
        Some((version >> 8) as u8)
    } else {
        None
    }
}

/// Human-readable version for diagnostics. Other wire families retain their number.
pub struct Version(pub u16);

impl core::fmt::Display for Version {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)?;
        if let Some(layout) = layout(self.0) {
            write!(f, " (wire 4 layout {layout})")?;
        }
        Ok(())
    }
}

pub(crate) const NOTE_ELF_TYPE: u32 = 0x5250_3104;
pub(crate) const NOTE_VERSION: u16 = version(LAYOUT);
pub(crate) const STATUS_ABI_VERSION: u16 = version(LAYOUT);
pub(crate) const SHM_HEADER_VERSION: u32 = version(LAYOUT) as u32;
pub(crate) const LINK_WAKE_ABI: u16 = version(LAYOUT);

/// Exclusive end of the words initialized by proc0, including reserved space.
pub const CLEAR_END: usize = 0x200;
pub const REGION_START: usize = CLEAR_END;
pub const LINK_PAGE_BASE: usize = REGION_START;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lab, link, note, status, wake, wake::mailbox};

    #[test]
    fn layout_three_identifiers() {
        assert_eq!(note::ELF_TYPE, 0x5250_3104);
        assert_eq!(note::VERSION, 0x304);
        assert_eq!(status::ABI_VERSION, 0x304);
        assert_eq!(status::ABI_VALUE, 0x0304_4c52);
        assert_eq!(wake::ABI, 0x304);
        assert_eq!(SHM_HEADER_VERSION, 0x304);
        assert_eq!(layout(3), None);
        assert_eq!(layout(4), Some(0));
        assert_eq!(layout(0x304), Some(3));
    }

    #[test]
    fn layout_three_boundaries() {
        assert_eq!(
            [
                link::HANDOFF_MAGIC,
                link::HANDOFF_PHYS_LOW,
                link::HANDOFF_PHYS_HIGH,
                link::HANDOFF_SIZE
            ],
            [0, 4, 8, 12]
        );
        assert_eq!(
            [link::SHM_GENERATION, link::SHM_STATUS, link::SHM_REQUEST],
            [0x18, 0x1c, 0x20]
        );
        assert_eq!(
            [
                status::EPOCH,
                status::ABI,
                status::PLAT_PCIE,
                status::PLAT_SCMI,
                status::END
            ],
            [0x40, 0x44, 0x48, 0x4c, 0xc0]
        );
        assert_eq!(
            [mailbox::START, mailbox::ACCEPTED_CAPS, mailbox::END],
            [0xc0, 0xd4, 0x100]
        );
        assert_eq!([CLEAR_END, REGION_START, LINK_PAGE_BASE], [0x200; 3]);
        assert_eq!(
            [lab::START, lab::LEN, crate::LINK_LEN],
            [0x3ec0, 0x40, 0x3f00]
        );
    }
}
