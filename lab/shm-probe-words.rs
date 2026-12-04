// This probe precedes link startup. Its request and result stay in the lab's link-page words.
pub const REQUEST: usize = 0x30;
pub const RESULT: usize = 0x24;
pub const PROBE: u32 = 2;
pub const PASS: u32 = 1;
pub const FAIL: u32 = 2;
