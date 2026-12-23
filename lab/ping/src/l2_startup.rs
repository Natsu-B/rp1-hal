//! LAB words of `lab/l2-startup`, as arguments of `rp1_proto::lab::slot`. Proc0 writes all but
//! [`COMMAND`].

/// Calls of the generated `enable` that proc0 has entered (rows H1 and H2).
pub const CALLS: usize = 0x24;
/// The epoch step Linux asks for (row H5).
pub const COMMAND: usize = 0x28;
/// H1: requests proc0 ignored. H2: timeouts it logged. H5: the last step it read back.
pub const REPLY: usize = 0x2c;
/// The TIMER µs (low 32 bits) at the entry of the current `enable` call. The heartbeat word
/// holds the same clock.
pub const ENTERED: usize = 0x30;
/// Which row this image runs, one of the constants below. Other lab images hold something else.
pub const IMAGE: usize = 0x34;

pub const H1: u32 = u32::from_be_bytes(*b"L2H1");
pub const H2: u32 = u32::from_be_bytes(*b"L2H2");
pub const H5: u32 = u32::from_be_bytes(*b"L2H5");

/// How long the `enable` call that has to admit the client waits (rows H1 and H2).
pub const ENABLE_S: u32 = 120;

/// Row H5: what each step writes, as (`EPOCH`, `BOOT_EPOCH`) after it.
pub const STEPS: [(u32, u32); 3] = [(3, 2), (4, 2), (4, 4)];
