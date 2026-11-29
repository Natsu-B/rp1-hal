#[allow(dead_code)]
pub const DELAY: u32 = 1 << 31;
#[allow(dead_code)]
pub const COUNT: u32 = u32::MAX - 1;
#[allow(dead_code)]
pub const PANIC: u32 = u32::MAX;
#[allow(dead_code)]
pub const STOP: u32 = u32::MAX - 2;

#[allow(dead_code)]
pub const FAULT: u32 = u32::MAX - 3;
#[allow(dead_code)]
pub const PROC0_PANIC: u32 = u32::MAX - 4;
#[allow(dead_code)]
pub const IDLE_BEGIN: u32 = u32::MAX - 5;
#[allow(dead_code)]
pub const IDLE_END: u32 = u32::MAX - 6;

// Channel probes use a separate pair so a service fence cannot free a reply slot.
#[allow(dead_code)]
pub const SERVICE_FENCE: u32 = u32::MAX - 7;
#[allow(dead_code)]
pub const CREDIT_RESUMED: u32 = u32::MAX - 8;
#[allow(dead_code)]
pub const CONTROL_NO_IPC: u32 = u32::MAX - 9;
#[allow(dead_code)]
pub const CONTROL_IPC: u32 = u32::MAX - 10;

#[allow(dead_code)]
pub const WAIT_RX: u32 = u32::MAX - 11;
#[allow(dead_code)]
pub const WAIT_TX: u32 = u32::MAX - 12;
#[allow(dead_code)]
pub const WAIT_TX_DROP: u32 = u32::MAX - 13;
#[allow(dead_code)]
pub const WAIT_RPC: u32 = u32::MAX - 14;

#[allow(dead_code)]
pub const WAIT_OK: u32 = u32::MAX - 15;
#[allow(dead_code)]
pub const WAIT_TIMEOUT: u32 = u32::MAX - 16;
#[allow(dead_code)]
pub const WAIT_LOST: u32 = u32::MAX - 17;
#[allow(dead_code)]
pub const WAIT_NONCE: u32 = 0x5fc1_b103;

#[allow(dead_code)]
pub const RESTART_COMMAND: u32 = u32::MAX - 18;

#[allow(dead_code)]
pub const GPIO_IRQ_COUNT: u32 = u32::MAX - 19;

#[allow(dead_code)]
pub const GPIO_LATENCY: u32 = u32::MAX - 20;

#[allow(dead_code)]
pub const GPIO_COINCIDENT: u32 = u32::MAX - 21;
