pub const DEADLINES: u32 = 100_000;
pub const PERIOD_US: u32 = 1_000;
pub const HEADER_WORDS: usize = 8;
pub const SAMPLE_WORDS: usize = 6;
pub const WORDS: usize = HEADER_WORDS + DEADLINES as usize * SAMPLE_WORDS;
pub type Trace = [u32; WORDS];
