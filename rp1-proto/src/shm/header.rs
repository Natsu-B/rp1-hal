//! The DDR region header: RP1 initializes and publishes it, Linux opens and checks it.
use super::HEADER_SIZE;
use super::HeaderError;
use super::access::{aligned, ld, st};
use super::wake::Words;
use crate::{
    barrier,
    note::{ShmKind, ShmRegion},
    wake::{self, BootEpoch, Session, SessionError, StartupError},
};

const MAGIC: [u8; 8] = *b"RP1SHM\0\0";
const VERSION: u32 = crate::wire::SHM_HEADER_VERSION;

/// Unpublished header. Only [`Self::publish`] commits its even generation.
pub struct HeaderInit {
    base: *mut u8,
    generation: u32,
    epoch: BootEpoch,
}

unsafe impl Send for HeaderInit {}

impl HeaderInit {
    /// Begin initialization. Generations advance within a boot and restart at 2 for
    /// a different boot epoch.
    ///
    /// # Safety
    /// The pointer is an aligned writable 64-byte mapping. Only proc0 may initialize. Old CPU writers and posted
    /// writes/DMA must be drained before reusing the reservation. This reads the odd
    /// generation back through the header window before modifying the reservation.
    pub unsafe fn begin(base: *mut u8, epoch: BootEpoch) -> Result<Self, SessionError> {
        let previous = if unsafe { ld(base, 56) } == epoch.word() {
            unsafe { ld(base, 12) }
        } else {
            0
        };
        let generation = Session::next_generation(previous)?;
        unsafe { st(base, 12, generation - 1) };
        barrier();
        let _ = unsafe { ld(base, 12) };
        barrier();
        Ok(Self {
            base,
            generation,
            epoch,
        })
    }

    fn write_fields(
        &self,
        note_sha256: &[u8; 32],
        regions: u32,
        uptime_us: u32,
        accepted_caps: u32,
    ) {
        let b = self.base;
        unsafe {
            st(
                b,
                0,
                u32::from_le_bytes([MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3]]),
            );
            st(
                b,
                4,
                u32::from_le_bytes([MAGIC[4], MAGIC[5], MAGIC[6], MAGIC[7]]),
            );
            st(b, 8, ((HEADER_SIZE as u32) << 16) | VERSION);
            for (i, w) in note_sha256.as_chunks::<4>().0.iter().enumerate() {
                st(b, 16 + i * 4, u32::from_le_bytes(*w));
            }
            st(b, 48, regions);
            st(b, 52, uptime_us);
            st(b, 56, self.epoch.word());
            st(b, 60, accepted_caps);
        }
    }
    /// Reset both sets of wake words in every ring, then commit the even generation.
    /// Other initialization (including draining any payload writes) must finish first.
    /// `check_window` checks link state and deadline at each publication boundary.
    ///
    /// # Safety
    /// The proc0 initializer owns both parts of each ring. `regions` is the complete
    /// validated layout for this reservation. The header and link bases must map
    /// the writable DDR reservation and link page for all those regions.
    // The firmware layout is fixed, so this lets block-only images omit the ring resets.
    #[inline(always)]
    pub unsafe fn publish(
        self,
        link: *mut u8,
        regions: &[ShmRegion<'_>],
        note_sha256: &[u8; 32],
        uptime_us: u32,
        accepted_caps: u32,
        mut check_window: impl FnMut() -> Result<(), StartupError>,
    ) -> Result<Session, StartupError> {
        if accepted_caps & !wake::KNOWN_CAPS != 0 {
            return Err(StartupError::Initialization);
        }
        let base = self.base;
        for region in regions {
            let (data, ctrl) = match region.kind {
                ShmKind::RingToLinux => (
                    base.wrapping_add(region.ddr_offset as usize),
                    link.wrapping_add(region.sram_offset as usize),
                ),
                ShmKind::RingToRp1 => (
                    link.wrapping_add(region.sram_offset as usize),
                    base.wrapping_add(region.ddr_offset as usize),
                ),
                ShmKind::Block { .. } => continue,
            };
            check_window()?;
            // Credit is reserved even on overwrite rings, which never arm it.
            unsafe {
                Words::rx(data, ctrl).reset();
                Words::reset_credit(data, ctrl);
            }
        }
        let epoch = self.epoch.word();
        check_window()?;
        self.write_fields(note_sha256, regions.len() as u32, uptime_us, accepted_caps);
        check_window()?;
        barrier();
        unsafe { st(base, 12, self.generation) };
        barrier();
        let _ = unsafe { ld(base, 12) };
        barrier();
        Session::new(epoch, self.generation).map_err(|_| StartupError::Initialization)
    }
}

/// Linux's read-only view of a published DDR region header.
#[derive(Clone, Copy)]
pub struct Header {
    base: *const u8,
    session: Session,
}
unsafe impl Send for Header {}
impl Header {
    /// Open a published header and match the NOTE hash, committed session and capabilities.
    /// [`HeaderError`] says which of them failed.
    ///
    /// # Safety
    /// The base stays a readable aligned 64-byte mapping. The caller verifies the
    /// matching mailbox result and link status.
    pub unsafe fn open(
        base: *const u8,
        note_sha256: &[u8; 32],
        session: Session,
        accepted_caps: u32,
    ) -> Result<Self, HeaderError> {
        if !aligned(base) {
            return Err(HeaderError::Misaligned);
        }
        let generation = unsafe { ld(base, 12) };
        barrier();
        let mut magic = [0u8; 8];
        unsafe {
            magic[..4].copy_from_slice(&ld(base, 0).to_le_bytes());
            magic[4..].copy_from_slice(&ld(base, 4).to_le_bytes());
        }
        if generation & 1 != 0 || generation == 0 {
            return Err(HeaderError::NotPublished);
        }
        if magic != MAGIC || unsafe { ld(base, 8) } != ((HEADER_SIZE as u32) << 16) | VERSION {
            return Err(HeaderError::Incompatible);
        }
        for (i, w) in note_sha256.as_chunks::<4>().0.iter().enumerate() {
            if unsafe { ld(base, 16 + i * 4) }.to_le_bytes() != *w {
                return Err(HeaderError::OtherFirmware);
            }
        }
        if unsafe { ld(base, 60) } != accepted_caps || accepted_caps & !wake::KNOWN_CAPS != 0 {
            return Err(HeaderError::Capabilities);
        }
        if generation != session.generation() {
            return Err(HeaderError::OtherSession);
        }
        let header = Self { base, session };
        barrier();
        header.session().map_err(|_| HeaderError::OtherSession)?;
        Ok(header)
    }

    /// Revalidate the attachment, including after a boot that reuses the generation.
    pub fn session(&self) -> Result<Session, SessionError> {
        let base = self.base;
        let generation = unsafe { ld(base, 12) };
        barrier();
        let epoch = unsafe { ld(base, 56) };
        barrier();
        let current = Session::new(epoch, generation)?;
        if current != self.session {
            return Err(SessionError::Restarted);
        }
        Ok(current)
    }

    pub fn regions(&self) -> u32 {
        unsafe { ld(self.base, 48) }
    }
}
