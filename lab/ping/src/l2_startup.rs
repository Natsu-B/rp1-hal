//! LAB words of `lab/l2-startup`, as arguments of `rp1_proto::lab::slot`. `lab-word` calls them
//! `ready`, `command` and `reply`.

/// Calls of the generated `enable` that proc0 has entered. Proc0 writes it.
pub const CALLS: usize = 0x24;
/// The epoch step Linux asks for (row H5).
pub const COMMAND: usize = 0x28;
/// Row H1: requests proc0 ignored. Row H5: the last step proc0 read back. Proc0 writes it.
pub const REPLY: usize = 0x2c;

/// Row H5: what each step writes, as (`EPOCH`, `BOOT_EPOCH`) after it.
pub const STEPS: [(u32, u32); 3] = [(3, 2), (4, 2), (4, 4)];
