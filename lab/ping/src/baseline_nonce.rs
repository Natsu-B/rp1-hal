pub const PREPARE: u32 = 0xe100_0000;
pub const WAKE: u32 = 0xe200_0000;
pub const TAG: u32 = 0xff00_0000;

pub fn prepare(value: u32) -> u32 {
    PREPARE | (value & !TAG)
}
