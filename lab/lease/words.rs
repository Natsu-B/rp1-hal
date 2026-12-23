//! The lab words of the lease image, for RP1 and its Linux client.

/// Commands, `seq << 8 | op` with `seq` 1..=255. The answer is `seq << 24 | value`, value 0
/// unless named.
pub const COMMAND: usize = rp1_proto::lab::slot(0x28);
pub const REPLY: usize = rp1_proto::lab::slot(0x2c);
/// proc1 calls `Safe::trip`.
pub const OP_TRIP: u32 = 1;
/// proc1 stops.
pub const OP_STOP_OWNER: u32 = 2;
/// proc0 stops with its interrupts masked, so its monitor never ticks again.
pub const OP_STOP_MONITOR: u32 = 3;
/// The value is the longest time, µs, between two new words in `LEASE` since the last `OP_GAP`.
pub const OP_GAP: u32 = 4;
/// Write synthetic trip records to `RECORD` until the next command: in the monitor's order, or
/// with `TRIP_ARM` last (the control).
pub const OP_RECORDS: u32 = 5;
pub const OP_RECORDS_MISORDERED: u32 = 6;

/// The synthetic record: state, arm, reason, time low, time high.
pub const RECORD: [usize; 5] = [
    rp1_proto::lab::slot(0x24),
    rp1_proto::lab::slot(0x30),
    rp1_proto::lab::slot(0x34),
    rp1_proto::lab::slot(0x38),
    rp1_proto::lab::slot(0x3c),
];
