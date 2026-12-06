//! The RP1 memory map as the checks read it, from rp1-proto's constants.
use rp1_proto::{DSRAM_START, IMAGE_END, ISRAM_START, LOCAL_LEN, SRAM_START};
use std::ops::Range;

/// Core-local instruction SRAM. Both cores carry the same ISRAM image.
pub const ISRAM: Range<u64> = ISRAM_START as u64..(ISRAM_START + LOCAL_LEN) as u64;
/// Core-local data SRAM: `.data`, `.bss` and the core's stack. Its end is the initial stack
/// pointer.
pub const DSRAM: Range<u64> = DSRAM_START as u64..(DSRAM_START + LOCAL_LEN) as u64;
/// The image in shared SRAM that the loader installs; the vector tables are at its start.
pub const IMAGE: Range<u64> = SRAM_START as u64..IMAGE_END as u64;

/// The bytes of a region (`ISRAM_BYTES`, ...), for limits and reports.
pub const ISRAM_BYTES: u64 = ISRAM.end - ISRAM.start;
pub const DSRAM_BYTES: u64 = DSRAM.end - DSRAM.start;
pub const IMAGE_BYTES: u64 = IMAGE.end - IMAGE.start;

/// Whether `len` bytes from `base` lie inside `region`.
pub fn within(base: u64, len: u64, region: Range<u64>) -> bool {
    base >= region.start && base.checked_add(len).is_some_and(|end| end <= region.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_are_the_rp1_memory_map() {
        assert_eq!(ISRAM, 0x1000_0000..0x1000_2000);
        assert_eq!(DSRAM, 0x1000_2000..0x1000_4000);
        assert_eq!(IMAGE, 0x2000_0000..0x2000_c000);
        assert_eq!((ISRAM_BYTES, DSRAM_BYTES, IMAGE_BYTES), (8192, 8192, 49152));
        assert!(within(0x1000_1ffc, 4, ISRAM));
        assert!(!within(0x1000_1ffd, 4, ISRAM));
        assert!(!within(u64::MAX, 1, IMAGE));
    }
}
