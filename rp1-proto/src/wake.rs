//! Link-wake ABI, shared by NOTE, link SRAM and the SHM header.

pub const ABI: u16 = crate::wire::LINK_WAKE_ABI;
pub const LATCHED_WAKE: u32 = 1 << 0;
pub const STARTUP_WAKE: u32 = 1 << 1;
pub const CREDIT_WAKE: u32 = 1 << 2;
pub const RPC_REPLY_WAKE: u32 = 1 << 3;
pub const KNOWN_CAPS: u32 = LATCHED_WAKE | STARTUP_WAKE | CREDIT_WAKE | RPC_REPLY_WAKE;
/// Capabilities offered by the IRQ profile with request-carried reply wake.
pub const IRQ_RPC_CAPS: u32 = LATCHED_WAKE | RPC_REPLY_WAKE;
pub const IRQ_STARTUP_CAPS: u32 = IRQ_RPC_CAPS | STARTUP_WAKE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum StartupError {
    Timeout = 0x14,
    Initialization = 0x15,
}

impl StartupError {
    pub fn from_status(status: u32) -> Option<Self> {
        [Self::Timeout, Self::Initialization]
            .into_iter()
            .find(|&error| error as u32 == status)
    }
}

/// Link-page offsets. Every field is an aligned LE u32 with one writer.
pub mod mailbox {
    pub const START: usize = crate::status::END;
    pub const LEN: usize = 64;
    pub const END: usize = START + LEN;

    // A copy of status::EPOCH. proc0 commits the offered caps by publishing this
    // word last, so a reader can distinguish mailbox admission from status startup.
    pub const BOOT_EPOCH: usize = START;
    pub const OFFERED_CAPS: usize = START + 4;
    // +8..+20 and +24..+28 are reserved zero.
    // proc0 commits the accepted mask by publishing link::SHM_STATUS.
    pub const ACCEPTED_CAPS: usize = START + 20;
    // Linux owns WAIT and ACK. The host IRQ owner owns SEQ.
    pub const WAIT: usize = START + 28;
    pub const SEQ: usize = START + 32;
    pub const ACK: usize = START + 36;
}

/// Link-page owner words indexed by the locked byte of rp1:link.
pub mod owner {
    pub const STARTUP: usize = 1;
    pub const LISTENER: usize = 3;
    /// Byte of endpoint 0; endpoint `i` is the `i`-th `SHM_REGION` record of the NOTE. The word of
    /// such a byte is reserved for its holder. Nobody writes it, and 0 says nothing about earlier
    /// owners.
    pub const ENDPOINTS: usize = 16;
    pub const DIRTY: u32 = 1;
    pub const CLEAN: u32 = 2;

    pub const fn offset(byte: usize) -> usize {
        0x140 + 4 * byte
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SessionError {
    NotReady,
    Restarted,
    Exhausted,
}

/// Startup and terminal notification tickets belong to a boot even before SHM is Ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BootEpoch(u32);

impl BootEpoch {
    pub fn new(word: u32) -> Result<Self, SessionError> {
        if word == 0 || word & 1 != 0 {
            return Err(SessionError::NotReady);
        }
        Ok(Self(word))
    }

    pub fn word(self) -> u32 {
        self.0
    }
}

/// An attachment is scoped to a boot and a committed (even) SHM generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Session {
    epoch: BootEpoch,
    generation: u32,
}
impl Session {
    pub fn new(epoch: u32, generation: u32) -> Result<Self, SessionError> {
        let epoch = BootEpoch::new(epoch)?;
        if generation == 0 || generation & 1 != 0 {
            return Err(SessionError::NotReady);
        }
        Ok(Self { epoch, generation })
    }

    pub fn epoch(self) -> u32 {
        self.epoch.word()
    }

    pub fn generation(self) -> u32 {
        self.generation
    }

    /// Even generation to commit after publishing its preceding odd value.
    pub fn next_generation(previous: u32) -> Result<u32, SessionError> {
        (previous | 1).checked_add(1).ok_or(SessionError::Exhausted)
    }
}

/// One aligned store to link::SHM_REQUEST publishes the entire request.
pub const REQUEST_TAG: u32 = 0x5251_0000;

/// Decide from one sample. An inadmissible request leaves the mailbox open.
pub fn startup_caps(word: u32, offered: u32, required: u32) -> Option<u32> {
    let caps = word & 0xffff;
    (word == REQUEST_TAG | caps && caps & !offered == 0 && caps & required == required)
        .then_some(caps)
}
