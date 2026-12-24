//! The RP1 ELF note descriptor, checked without allocation.
use core::fmt;

pub const MAGIC: &[u8; 8] = b"RP1NOTE\0";
pub const ELF_TYPE: u32 = crate::wire::NOTE_ELF_TYPE;
/// Descriptor version for current firmware.
pub const VERSION: u16 = crate::wire::NOTE_VERSION;
pub const HEADER_LEN: usize = 32;
pub const FIRMWARE: u16 = 1;
pub const ENTRY: u16 = 2;
pub const OWNERSHIP: u16 = 0x10;

/// Stable kind bytes in OWNERSHIP claims; do not renumber.
pub mod ownership_kind {
    /// A GPIO pin; the id is its pin number.
    pub const PIN: u8 = 1;
    /// A peripheral block; the id is a `crate::BlockId`.
    pub const BLOCK: u8 = 2;
    /// A timer alarm; the id is its alarm number.
    pub const TIMER_ALARM: u8 = 3;
    /// A GPIO bank's voltage; the id is its bank number.
    pub const BANK_VOLTAGE: u8 = 4;
    /// System clock authority; id 0 denotes the RP1 clocks.
    pub const CLOCK: u8 = 5;
    /// GPIO interrupt capability; id 0 denotes bank 0, separately from pin ownership.
    pub const GPIO_IRQ_BANK: u8 = 6;
}

pub const CLOCK: u16 = 0x11;
pub const LOG: u16 = 0x12;
pub const BOOT: u16 = 0x13;
pub const SHM_AREA: u16 = 0x20;
pub const SHM_REGION: u16 = 0x21;
pub const LINK: u16 = 0x22;
/// Non-critical record containing one logical RPC name.
pub const RPC: u16 = 0x23;
/// Critical wake record containing the wake ABI, mailbox layout, routes and capabilities.
pub const LINK_WAKE: u16 = 0x24;

/// The name of a record kind, for diagnostics.
pub fn record_name(kind: u16) -> &'static str {
    match kind {
        FIRMWARE => "FIRMWARE",
        ENTRY => "ENTRY",
        OWNERSHIP => "OWNERSHIP",
        CLOCK => "CLOCK",
        LOG => "LOG",
        BOOT => "BOOT",
        SHM_AREA => "SHM_AREA",
        SHM_REGION => "SHM_REGION",
        LINK => "LINK",
        RPC => "RPC",
        LINK_WAKE => "LINK_WAKE",
        PLATFORM => "PLATFORM",
        SAFETY => "SAFETY",
        LAB => "LAB",
        _ => "unknown",
    }
}

/// Why a note was refused. Records are named by their kind ([`record_name`]). Every variant
/// but [`Error::OtherType`], [`Error::OtherVersion`], [`Error::UnknownCritical`] and
/// [`Error::WakeAbi`] means the note was not produced by rp1-build from a valid declaration
/// (or was damaged after it), so the remedy is to rebuild the firmware. Those four mean the
/// firmware and the reader come from different trees: build both from the same tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// The ELF note envelope is malformed: name, sizes or padding.
    Envelope,
    /// The ELF note envelope has type `found`, not [`ELF_TYPE`]. Build the firmware and the
    /// reader from the same tree.
    OtherType { found: u32 },
    /// The descriptor has version `found`, not [`VERSION`]. Build the firmware and the reader
    /// from the same tree.
    OtherVersion { found: u16 },
    /// The descriptor header is wrong: magic, header or total length, reserved words or CRC.
    Header,
    /// The record framing breaks at this byte offset of the descriptor: a truncated record
    /// header, a length past the end, nonzero padding or unknown flags.
    Framing { offset: usize },
    /// A record of this kind has a value or flags this reader refuses.
    Record { kind: u16 },
    /// A record of this kind appears more often than allowed (once; `SHM_REGION` 32 times).
    Duplicate { kind: u16 },
    /// A record of this kind is absent although the note needs it: it is mandatory, or another
    /// record depends on it (`LINK_WAKE` for `SHM_REGION` or a LINK host vector, `LINK` for
    /// `LINK_WAKE`).
    Missing { kind: u16 },
    /// A record of this kind is marked critical, and this build does not know it. Build the
    /// firmware and the reader from the same tree.
    UnknownCritical { kind: u16 },
    /// The `LINK_WAKE` record has wake ABI `found`, not the one this build reads. Build the
    /// firmware and the reader from the same tree.
    WakeAbi { found: u16 },
    /// A record of kind `kind` contradicts the record of kind `with`.
    Conflict { kind: u16, with: u16 },
    /// The `SHM_REGION` records at indices `first` and `second` (counted from 0 in note order)
    /// overlap in DDR or in SRAM.
    Overlap { first: usize, second: usize },
    /// The `SHM_REGION` records at indices `first` and `second` have the same name.
    SameName { first: usize, second: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Envelope => f.write_str("the ELF note envelope is malformed"),
            Self::OtherType { found } => write!(
                f,
                "the ELF note has type {found:#x}, this reader reads {ELF_TYPE:#x}"
            ),
            Self::OtherVersion { found } => write!(
                f,
                "the note descriptor has version {}, this reader reads {}",
                crate::wire::Version(found),
                crate::wire::Version(VERSION)
            ),
            Self::Header => f.write_str("the note header is malformed"),
            Self::Framing { offset } => write!(f, "the note record at byte {offset} is malformed"),
            Self::Record { kind } => write!(f, "the {} record is malformed", record_name(kind)),
            Self::Duplicate { kind } => write!(f, "the {} record is repeated", record_name(kind)),
            Self::Missing { kind } => {
                write!(f, "the mandatory {} record is missing", record_name(kind))
            }
            Self::UnknownCritical { kind } => {
                write!(
                    f,
                    "the note has an unknown critical record of kind {kind:#x}"
                )
            }
            Self::WakeAbi { found } => write!(
                f,
                "the LINK_WAKE record has wake ABI {}, this reader reads {}",
                crate::wire::Version(found),
                crate::wire::Version(crate::wake::ABI)
            ),
            Self::Conflict { kind, with } => write!(
                f,
                "the {} record contradicts the {} record",
                record_name(kind),
                record_name(with)
            ),
            Self::Overlap { first, second } => {
                write!(f, "SHM_REGION records {first} and {second} overlap")
            }
            Self::SameName { first, second } => {
                write!(
                    f,
                    "SHM_REGION records {first} and {second} have the same name"
                )
            }
        }
    }
}

impl core::error::Error for Error {}

/// Decode the length-prefixed name in an RPC record.
pub fn rpc_name(mut value: &[u8]) -> Result<&str, Error> {
    take_string(&mut value)
        .filter(|name| value.is_empty() && !name.is_empty())
        .ok_or(Error::Record { kind: RPC })
}

pub const fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    let mut i = 0;
    while i < bytes.len() {
        crc ^= bytes[i] as u32;
        let mut j = 0;
        while j < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320u32 & 0u32.wrapping_sub(crc & 1));
            j += 1;
        }
        i += 1;
    }
    !crc
}

/// The little-endian `u16` at `at`, `None` past the end.
pub fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().unwrap(),
    ))
}
/// The little-endian `u32` at `at`, `None` past the end.
pub fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().unwrap(),
    ))
}

#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    pub kind: u16,
    pub flags: u16,
    pub value: &'a [u8],
}

#[derive(Clone, Copy)]
pub struct Note<'a> {
    bytes: &'a [u8],
}

impl<'a> Note<'a> {
    /// Validate a descriptor. [`Error::OtherVersion`] marks another descriptor version; every
    /// other error names the record or the byte offset that failed.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
            return Err(Error::Header);
        }
        // The header is 32 bytes long, so every field below is present.
        let word = |at| u32_at(bytes, at).unwrap_or_default();
        let version = u16_at(bytes, 8).unwrap_or_default();
        if version != VERSION {
            return Err(Error::OtherVersion { found: version });
        }
        if u16_at(bytes, 10) != Some(32)
            || word(12) as usize != bytes.len()
            || word(16) != 0
            || word(24) != 1
            || word(28) != 0
            || word(20) != crc32(&bytes[32..])
        {
            return Err(Error::Header);
        }
        let note = Self { bytes };
        let mut seen = 0u32;
        let mut regions = 0;
        for record in note.records() {
            let r = record?;
            validate_record(&r)?;
            if r.kind == LINK_WAKE && r.flags != 1 {
                return Err(Error::Record { kind: LINK_WAKE });
            }
            let index = match r.kind {
                FIRMWARE => Some(0),
                ENTRY => Some(1),
                OWNERSHIP => Some(2),
                CLOCK => Some(3),
                LOG => Some(4),
                BOOT => Some(5),
                SHM_AREA => Some(6),
                SHM_REGION => {
                    regions += 1;
                    if regions > 32 {
                        return Err(Error::Duplicate { kind: SHM_REGION });
                    }
                    None
                }
                LINK => Some(7),
                LINK_WAKE => Some(8),
                PLATFORM => Some(9),
                SAFETY => Some(10),
                LAB => Some(11),
                _ if r.flags & 1 != 0 => return Err(Error::UnknownCritical { kind: r.kind }),
                _ => None,
            };
            if let Some(i) = index {
                if seen & (1 << i) != 0 {
                    return Err(Error::Duplicate { kind: r.kind });
                }
                seen |= 1 << i;
            }
        }
        let mandatory = [
            (0, FIRMWARE),
            (1, ENTRY),
            (2, OWNERSHIP),
            (3, CLOCK),
            (5, BOOT),
            (6, SHM_AREA),
            (9, PLATFORM),
            (10, SAFETY),
        ];
        if let Some((_, kind)) = mandatory
            .into_iter()
            .find(|(bit, _)| seen & (1 << bit) == 0)
        {
            return Err(Error::Missing { kind });
        }
        if note.get(LINK_WAKE).is_some() && note.get(LINK).is_none() {
            return Err(Error::Missing { kind: LINK });
        }
        if regions != 0 && note.get(LINK_WAKE).is_none() {
            return Err(Error::Missing { kind: LINK_WAKE });
        }
        note.validate_pio()?;
        let wake_link = if let Some(record) = note.get(LINK_WAKE) {
            let wake = LinkWake::parse(record.value)?;
            let link = LinkV2::parse(note.get(LINK).ok_or(Error::Missing { kind: LINK })?)?;
            link.check_routes(wake)?;
            if let Some(pin) = wake.startup_doorbell {
                let ownership = note
                    .get(OWNERSHIP)
                    .ok_or(Error::Missing { kind: OWNERSHIP })?
                    .value;
                let entries = ownership[4..].as_chunks::<4>().0;
                let has_bank =
                    |core| entries.contains(&[ownership_kind::GPIO_IRQ_BANK, core, 0, 0]);
                if !entries.contains(&[ownership_kind::PIN, 1, pin, 0])
                    || !has_bank(1)
                    || (wake.owner == 1 && !has_bank(2))
                {
                    return Err(Error::Conflict {
                        kind: LINK_WAKE,
                        with: OWNERSHIP,
                    });
                }
            }
            Some((link, wake.offered_caps & crate::wake::CREDIT_WAKE != 0))
        } else {
            // Without link wake nothing binds a host vector. A status-only LINK keeps its
            // heartbeat and doorbell metadata.
            if let Some(link) = note.get(LINK)
                && LinkV2::parse(link)?
                    .cores
                    .iter()
                    .any(|core| core.host_irq_vector.is_some())
            {
                return Err(Error::Missing { kind: LINK_WAKE });
            }
            None
        };
        let area = note.shm_area();
        let lab = note.lab().is_some();
        let mut sram_end = crate::wire::REGION_START;
        let mut ddr_end = crate::shm::HEADER_REGION_SIZE as u32;
        for (second, record) in note
            .records()
            .filter_map(Result::ok)
            .filter(|r| r.kind == SHM_REGION)
            .enumerate()
        {
            let r = ShmRegion::parse(record.value)?;
            if let Some((link, credit)) = wake_link
                && r.notify_irq
            {
                // ShmRegion::parse admits only core numbers 1 and 2.
                let route = link.cores[usize::from(r.core) - 1];
                let rpc = r
                    .name
                    .strip_suffix("-up")
                    .or_else(|| r.name.strip_suffix("-dn"))
                    .is_some_and(|name| {
                        note.records()
                            .filter_map(Result::ok)
                            .any(|r| r.kind == RPC && rpc_name(r.value) == Ok(name))
                    });
                let credit = credit && crate::shm::wake::uses_credit(true, r.overwrite, rpc);
                if ((credit || r.kind == ShmKind::RingToLinux) && route.host_irq_vector.is_none())
                    || ((credit || r.kind == ShmKind::RingToRp1) && route.route == Route::None)
                {
                    return Err(Error::Conflict {
                        kind: SHM_REGION,
                        with: LINK,
                    });
                }
            }
            if r.sram_len != 0 {
                sram_end = sram_end.max(usize::from(r.sram_offset) + usize::from(r.sram_len));
                if lab && sram_end > crate::lab::START {
                    return Err(Error::Conflict {
                        kind: SHM_REGION,
                        with: LAB,
                    });
                }
            }
            // The individual decoder has already checked that this addition fits.
            if r.ddr_offset > ddr_end || r.ddr_offset + r.ddr_len > area.size {
                return Err(Error::Conflict {
                    kind: SHM_REGION,
                    with: SHM_AREA,
                });
            }
            ddr_end = r.ddr_offset + r.ddr_len;
            for (first, other) in note
                .records()
                .filter_map(Result::ok)
                .filter(|o| o.kind == SHM_REGION)
                .enumerate()
                .take(second)
            {
                let o = ShmRegion::parse(other.value)?;
                if r.name == o.name {
                    return Err(Error::SameName { first, second });
                }
                let overlap =
                    |a: u32, n: u32, b: u32, m: u32| n != 0 && m != 0 && a < b + m && b < a + n;
                if overlap(r.ddr_offset, r.ddr_len, o.ddr_offset, o.ddr_len)
                    || overlap(
                        r.sram_offset.into(),
                        r.sram_len.into(),
                        o.sram_offset.into(),
                        o.sram_len.into(),
                    )
                {
                    return Err(Error::Overlap { first, second });
                }
            }
        }
        if sram_end != usize::from(area.sram_end) {
            return Err(Error::Conflict {
                kind: SHM_REGION,
                with: SHM_AREA,
            });
        }
        Ok(note)
    }
    pub fn version(&self) -> u16 {
        VERSION
    }
    pub fn records(&self) -> Records<'a> {
        Records {
            bytes: &self.bytes[32..],
            offset: HEADER_LEN,
        }
    }
    fn validate_pio(&self) -> Result<(), Error> {
        use ownership_kind::{BLOCK, CLOCK as CLOCK_CLAIM, PIN};
        const BAD: Error = Error::Record { kind: OWNERSHIP };
        let claims = self
            .get(OWNERSHIP)
            .ok_or(Error::Missing { kind: OWNERSHIP })?
            .value[4..]
            .as_chunks::<4>()
            .0;
        let mut pio = claims.iter().filter(|c| {
            c[0] == BLOCK && u16::from_le_bytes([c[2], c[3]]) == crate::BlockId::Pio as u16
        });
        let Some(owner) = pio.next() else {
            return Ok(());
        };
        let clock = self.get(CLOCK).ok_or(Error::Missing { kind: CLOCK })?.value;
        if owner[1] == 3
            || pio.next().is_some()
            || !claims
                .iter()
                .filter(|c| c[0] == CLOCK_CLAIM)
                .eq([[CLOCK_CLAIM, 3, 0, 0]].iter())
        {
            return Err(BAD);
        }
        if clock[0] != 1 || u32_at(clock, 1) != Some(200_000_000) {
            return Err(Error::Conflict {
                kind: OWNERSHIP,
                with: CLOCK,
            });
        }
        // GPIO ownership is exclusive within bank 0, including the shared UART0 log pins.
        let mut pins = 0u32;
        for c in claims.iter().filter(|c| c[0] == PIN) {
            let pin = u16::from_le_bytes([c[2], c[3]]);
            if pin >= 28 || pins & (1 << pin) != 0 {
                return Err(BAD);
            }
            pins |= 1 << pin;
        }
        Ok(())
    }

    pub fn get(&self, kind: u16) -> Option<Record<'a>> {
        self.records()
            .filter_map(Result::ok)
            .find(|r| r.kind == kind)
    }
    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }
    /// The shared-memory area, which [`Note::parse`] requires and validates.
    pub fn shm_area(&self) -> ShmArea {
        self.get(SHM_AREA)
            .and_then(|record| ShmArea::parse(record.value).ok())
            .expect("Note::parse validated SHM_AREA")
    }
    /// Physical address and length of `rp1:shm`: the DDR parts of all regions, from the end of the
    /// header to the end of the last region. `None` without a region.
    pub fn shm_window(&self) -> Option<(u64, u32)> {
        let header = crate::shm::HEADER_REGION_SIZE as u32;
        // `Note::parse` checked that the regions follow the header without a gap.
        let end = self
            .records()
            .filter_map(Result::ok)
            .filter(|r| r.kind == SHM_REGION)
            .filter_map(|r| ShmRegion::parse(r.value).ok())
            .map(|r| r.ddr_offset + r.ddr_len)
            .max()?;
        Some((self.shm_area().phys + u64::from(header), end - header))
    }
    /// The validated, fixed lab window, if declared.
    pub fn lab(&self) -> Option<Lab> {
        self.get(LAB).map(|_| Lab)
    }
}

fn take_string<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
    let (&n, rest) = bytes.split_first()?;
    let s = rest.get(..n as usize)?;
    *bytes = &rest[n as usize..];
    core::str::from_utf8(s).ok()
}
fn validate_record(r: &Record<'_>) -> Result<(), Error> {
    let v = r.value;
    let bad = Error::Record { kind: r.kind };
    if matches!(
        r.kind,
        FIRMWARE | ENTRY | OWNERSHIP | CLOCK | BOOT | SHM_AREA | SHM_REGION
    ) && r.flags != 1
        || r.kind == RPC && r.flags != 0
    {
        return Err(bad);
    }
    let valid = match r.kind {
        FIRMWARE => {
            let mut b = v;
            take_string(&mut b).ok_or(bad)?;
            take_string(&mut b).ok_or(bad)?;
            b.len() == 52
        }
        ENTRY => v.len() == 20,
        OWNERSHIP => {
            let n = u32_at(v, 0).ok_or(bad)? as usize;
            n.checked_mul(4).and_then(|n| n.checked_add(4)) == Some(v.len())
                && v[4..].as_chunks::<4>().0.iter().all(|c| {
                    (ownership_kind::PIN..=ownership_kind::GPIO_IRQ_BANK).contains(&c[0])
                        && (1..=3).contains(&c[1])
                })
        }
        CLOCK => v.len() == 5 && (1..=2).contains(&v[0]),
        LOG => v.len() == 5 && v[0] == 1 && u32_at(v, 1) != Some(0),
        BOOT => {
            let mut b = v.get(64..).ok_or(bad)?;
            take_string(&mut b).ok_or(bad)?;
            b.is_empty()
        }
        SHM_AREA => ShmArea::parse(v).is_ok(),
        SHM_REGION => ShmRegion::parse(v).is_ok(),
        RPC => rpc_name(v).is_ok(),
        LINK => LinkV2::parse(*r).is_ok(),
        LINK_WAKE => {
            LinkWake::parse(v)?;
            true
        }
        PLATFORM => Platform::parse(*r).is_ok(),
        SAFETY => SafetyRecord::parse(*r).is_ok(),
        LAB => Lab::parse(*r).is_ok(),
        0x25..=0x27 => false,
        _ => true,
    };
    if valid { Ok(()) } else { Err(bad) }
}

/// SHM_AREA: the whole Linux DDR reservation (one per note).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShmArea {
    /// Bytes of the reservation (multiple of 1 MiB, at least 1 MiB).
    pub size: u32,
    /// SRAM handoff/link-page base the loader writes (`crate::HANDOFF`).
    pub handoff: u32,
    /// End of the link-page bytes used by rings (offset from the link page).
    pub sram_end: u16,
    /// Physical (CPU) address of the reservation.
    pub phys: u64,
}
pub const SHM_AREA_LEN: usize = 24;
impl ShmArea {
    pub fn parse(v: &[u8]) -> Result<Self, Error> {
        Self::decode(v).ok_or(Error::Record { kind: SHM_AREA })
    }
    fn decode(v: &[u8]) -> Option<Self> {
        let a = Self {
            size: u32_at(v, 0)?,
            handoff: u32_at(v, 8)?,
            sram_end: u16_at(v, 12)?,
            phys: u64::from(u32_at(v, 16)?) | (u64::from(u32_at(v, 20)?) << 32),
        };
        let valid = v.len() == SHM_AREA_LEN
            && u32_at(v, 4)? == 65536
            && u16_at(v, 14)? == 0
            && a.size >= 0x10_0000
            && a.size.is_multiple_of(0x10_0000)
            && a.size <= crate::SHM_MAX
            && a.phys.is_multiple_of(0x20_0000)
            && a.phys == crate::SHM_PHYS
            && a.handoff == crate::HANDOFF
            && (crate::wire::REGION_START..=crate::LINK_LEN).contains(&usize::from(a.sram_end));
        valid.then_some(a)
    }
    pub fn encode(&self) -> [u8; SHM_AREA_LEN] {
        let mut v = [0; SHM_AREA_LEN];
        v[0..4].copy_from_slice(&self.size.to_le_bytes());
        v[4..8].copy_from_slice(&65536u32.to_le_bytes());
        v[8..12].copy_from_slice(&self.handoff.to_le_bytes());
        v[12..14].copy_from_slice(&self.sram_end.to_le_bytes());
        v[16..24].copy_from_slice(&self.phys.to_le_bytes());
        v
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShmKind {
    /// Ring from RP1 to Linux: slots and head in DDR, tail in the link page.
    RingToLinux,
    /// Ring from Linux to RP1: slots and head in the link page, tail in DDR.
    RingToRp1,
    Block {
        writer: Writer,
    },
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Writer {
    Rp1,
    Linux,
    Both,
}

/// SHM_REGION: one declared `shm`. Offsets are relative to the DDR reservation and the link page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShmRegion<'a> {
    pub kind: ShmKind,
    /// 1 = proc0, 2 = proc1.
    pub core: u8,
    pub notify_irq: bool,
    pub overwrite: bool,
    pub ddr_offset: u32,
    pub ddr_len: u32,
    pub sram_offset: u16,
    pub sram_len: u16,
    pub elem_size: u32,
    pub depth: u32,
    pub type_id: u64,
    pub name: &'a str,
    pub type_name: &'a str,
}
impl<'a> ShmRegion<'a> {
    pub fn parse(v: &'a [u8]) -> Result<Self, Error> {
        Self::decode(v).ok_or(Error::Record { kind: SHM_REGION })
    }
    fn decode(v: &'a [u8]) -> Option<Self> {
        let mut b = v.get(44..)?;
        let name = take_string(&mut b)?;
        let type_name = take_string(&mut b)?;
        let depth = u32_at(v, 24)?;
        let elem_size = u32_at(v, 20)?;
        let kind = match (v[0], v[1], v[5]) {
            (1, 1, 0) => ShmKind::RingToLinux,
            (1, 2, 0) => ShmKind::RingToRp1,
            (3, 0, w @ 1..=3) => ShmKind::Block {
                writer: [Writer::Rp1, Writer::Linux, Writer::Both][w as usize - 1],
            },
            _ => return None,
        };
        let ring = !matches!(kind, ShmKind::Block { .. });
        let r = Self {
            kind,
            core: v[2],
            notify_irq: v[3] == 1,
            overwrite: v[6] == 2,
            ddr_offset: u32_at(v, 8)?,
            ddr_len: u32_at(v, 12)?,
            sram_offset: u16_at(v, 16)?,
            sram_len: u16_at(v, 18)?,
            elem_size,
            depth,
            type_id: u64::from(u32_at(v, 28)?) | (u64::from(u32_at(v, 32)?) << 32),
            name,
            type_name,
        };
        let valid = b.is_empty()
            && !name.is_empty()
            && name != crate::uio::SHM
            && matches!(v[2], 1 | 2)
            && v[3] <= 1
            && v[4] == 1
            && (1..=2).contains(&v[6])
            && v[7] == 1
            && elem_size != 0
            && elem_size <= crate::SHM_MAX - 8
            && (!ring || (depth.is_power_of_two() && depth <= 1 << 30 && elem_size <= 0xffff))
            && (ring || (depth == 0 && v[6] == 1))
            && r.ddr_offset.is_multiple_of(65536)
            && r.ddr_len.is_multiple_of(65536)
            && r.ddr_len != 0;
        if !valid {
            return None;
        }
        let (ddr, sram) = r.storage()?;
        let start = usize::from(r.sram_offset);
        let end = start.checked_add(sram)?;
        if ddr > r.ddr_len as usize
            || sram != usize::from(r.sram_len)
            || (r.ddr_offset as usize) < crate::shm::HEADER_REGION_SIZE
            || r.ddr_offset
                .checked_add(r.ddr_len)
                .is_none_or(|e| e > crate::SHM_MAX)
            || (sram == 0 && start != 0)
            || (sram != 0
                && (start < crate::wire::REGION_START
                    || !start.is_multiple_of(64)
                    || end > crate::LINK_LEN
                    || (start < 0x18c0 && end > 0x17c0)))
        {
            return None;
        }
        Some(r)
    }
    /// Bytes this region needs in DDR and in the link page; `None` if a ring body does not
    /// fit 32 bits (checked arithmetic, identical on RP1 and the host).
    pub fn storage(&self) -> Option<(usize, usize)> {
        let body = || crate::shm::ring_body_size(self.elem_size as usize, self.depth as usize);
        Some(match self.kind {
            ShmKind::RingToLinux => (body()?, crate::shm::CONTROL_SIZE),
            ShmKind::RingToRp1 => (crate::shm::CONTROL_SIZE, body()?),
            ShmKind::Block { .. } => (crate::shm::block_size(self.elem_size as usize), 0),
        })
    }
}

/// Critical wake record, 16 bytes, little-endian:
///
/// - 0: wake ABI (u16)
/// - 2: link-page mailbox start (u16 = 0xc0)
/// - 4: mailbox length (u16 = 64)
/// - 6: MSI-X owner (u8, 0 = proc0, 1 = proc1)
/// - 7: proc0 startup doorbell pin (u8, 0xff if STARTUP_WAKE is absent)
/// - 8: required capabilities (u32)
/// - 12: offered capabilities (u32)
///
/// Only the vector owner may declare an IRQ-notified RP1-to-Linux ring.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinkWake {
    pub required_caps: u32,
    pub offered_caps: u32,
    pub owner: u8,
    pub startup_doorbell: Option<u8>,
}

impl LinkWake {
    pub const LEN: usize = 16;

    /// [`Error::WakeAbi`] for a record of the right length with another wake ABI,
    /// [`Error::Record`] for any other refusal.
    pub fn parse(v: &[u8]) -> Result<Self, Error> {
        match u16_at(v, 0) {
            Some(found) if v.len() == Self::LEN && found != crate::wake::ABI => {
                Err(Error::WakeAbi { found })
            }
            _ => Self::decode(v).ok_or(Error::Record { kind: LINK_WAKE }),
        }
    }
    fn decode(v: &[u8]) -> Option<Self> {
        use crate::wake::{self, mailbox};
        if v.len() != Self::LEN
            || u16_at(v, 0)? != wake::ABI
            || usize::from(u16_at(v, 2)?) != mailbox::START
            || usize::from(u16_at(v, 4)?) != mailbox::LEN
            || v[6] > 1
        {
            return None;
        }
        let config = Self {
            required_caps: u32_at(v, 8)?,
            offered_caps: u32_at(v, 12)?,
            owner: v[6],
            startup_doorbell: match v[7] {
                0xff => None,
                pin @ 0..=27 => Some(pin),
                _ => return None,
            },
        };
        if config.required_caps & !config.offered_caps != 0
            || config.required_caps & !wake::KNOWN_CAPS != 0
            || config.offered_caps & wake::LATCHED_WAKE == 0
            || (config.offered_caps & wake::STARTUP_WAKE != 0) != config.startup_doorbell.is_some()
        {
            return None;
        }
        Some(config)
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        use crate::wake::{self, mailbox};
        let mut v = [0; Self::LEN];
        v[..2].copy_from_slice(&wake::ABI.to_le_bytes());
        v[2..4].copy_from_slice(&(mailbox::START as u16).to_le_bytes());
        v[4..6].copy_from_slice(&(mailbox::LEN as u16).to_le_bytes());
        v[6] = self.owner;
        v[7] = self.startup_doorbell.unwrap_or(0xff);
        v[8..12].copy_from_slice(&self.required_caps.to_le_bytes());
        v[12..16].copy_from_slice(&self.offered_caps.to_le_bytes());
        v
    }
}

pub struct Records<'a> {
    bytes: &'a [u8],
    /// Descriptor offset of `bytes`.
    offset: usize,
}
impl<'a> Iterator for Records<'a> {
    type Item = Result<Record<'a>, Error>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.bytes.is_empty() {
            return None;
        }
        let record = (|| {
            let kind = u16_at(self.bytes, 0)?;
            let flags = u16_at(self.bytes, 2)?;
            if flags & !1 != 0 && !matches!(kind, LINK | PLATFORM | SAFETY | LAB | 0x25..=0x27) {
                return None;
            }
            let len = u32_at(self.bytes, 4)? as usize;
            let end = 8usize.checked_add(len)?;
            let padded = end.checked_add(3)? & !3;
            let value = self.bytes.get(8..end)?;
            if self.bytes.get(end..padded)?.iter().any(|b| *b != 0) {
                return None;
            }
            self.bytes = self.bytes.get(padded..)?;
            self.offset += padded;
            Some(Record { kind, flags, value })
        })();
        Some(record.ok_or_else(|| {
            self.bytes = &[];
            Error::Framing {
                offset: self.offset,
            }
        }))
    }
}

/// Extract the descriptor from ELF `.note.rp1`. The envelope has namesz 4, descsz,
/// type [`ELF_TYPE`], name `RP1\0`, then the versioned descriptor zero-padded to 4 bytes.
/// An RP1 envelope of another type is [`Error::OtherType`]; a descriptor too short for its
/// version is [`Error::Header`], one of another version [`Error::OtherVersion`]. For
/// descriptor validation, see [`Note::parse`].
pub fn descriptor(section: &[u8]) -> Result<&[u8], Error> {
    let desc = (|| {
        if u32_at(section, 0)? != 4 || section.get(12..16) != Some(b"RP1\0") {
            return None;
        }
        let end = 16usize.checked_add(u32_at(section, 4)? as usize)?;
        let padded = end.checked_add(3)? & !3;
        if section.len() != padded || section[end.min(section.len())..].iter().any(|b| *b != 0) {
            return None;
        }
        section.get(16..end)
    })()
    .ok_or(Error::Envelope)?;
    // The envelope check above read the name at 12..16, so the type word is present.
    let found = u32_at(section, 8).ok_or(Error::Envelope)?;
    if found != ELF_TYPE {
        return Err(Error::OtherType { found });
    }
    let found = u16_at(desc, 8).ok_or(Error::Header)?;
    if found != VERSION {
        return Err(Error::OtherVersion { found });
    }
    Ok(desc)
}

impl ShmRegion<'_> {
    /// Bytes of the record value before the two strings.
    pub const FIXED_LEN: usize = 44;

    /// Bytes of the encoded record value.
    pub fn encoded_len(&self) -> usize {
        Self::FIXED_LEN + 2 + self.name.len() + self.type_name.len()
    }

    /// Writes the SHM_REGION record value into `out` (at least [`Self::encoded_len`] bytes)
    /// and returns its length: the fixed part, then `name` and `type_name` with one length
    /// byte each. `None` if `out` is too short or a string is longer than 255 bytes. The
    /// encoding is not validated; [`Self::parse`] does that.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let (kind, direction, writer) = match self.kind {
            ShmKind::RingToLinux => (1, 1, 0),
            ShmKind::RingToRp1 => (1, 2, 0),
            ShmKind::Block { writer } => (
                3,
                0,
                match writer {
                    Writer::Rp1 => 1,
                    Writer::Linux => 2,
                    Writer::Both => 3,
                },
            ),
        };
        let out = out.get_mut(..self.encoded_len())?;
        let (fixed, strings) = out.split_at_mut(Self::FIXED_LEN);
        fixed[..8].copy_from_slice(&[
            kind,
            direction,
            self.core,
            u8::from(self.notify_irq),
            1,
            writer,
            if self.overwrite { 2 } else { 1 },
            1,
        ]);
        fixed[8..12].copy_from_slice(&self.ddr_offset.to_le_bytes());
        fixed[12..16].copy_from_slice(&self.ddr_len.to_le_bytes());
        fixed[16..18].copy_from_slice(&self.sram_offset.to_le_bytes());
        fixed[18..20].copy_from_slice(&self.sram_len.to_le_bytes());
        fixed[20..24].copy_from_slice(&self.elem_size.to_le_bytes());
        fixed[24..28].copy_from_slice(&self.depth.to_le_bytes());
        fixed[28..36].copy_from_slice(&self.type_id.to_le_bytes());
        fixed[36..44].fill(0);
        let (name, type_name) = strings.split_at_mut(1 + self.name.len());
        for (out, s) in [(name, self.name), (type_name, self.type_name)] {
            out[0] = u8::try_from(s.len()).ok()?;
            out[1..].copy_from_slice(s.as_bytes());
        }
        Some(out.len())
    }
}

mod records;
pub use records::{LAB, Lab, LinkCoreV2, LinkV2, PLATFORM, Platform, Route, SAFETY, SafetyRecord};

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;

    #[test]
    fn an_rpc_record_must_hold_one_name() {
        let rpc = |flags, value: &'static [u8]| Record {
            kind: RPC,
            flags,
            value,
        };
        assert_eq!(validate_record(&rpc(0, b"\x03ctl")), Ok(()));
        for (flags, value) in [
            (0, &b"\x00"[..]),
            (0, b""),
            (0, b"\x05ctl"),
            (0, b"\x03ctlx"),
            (1, b"\x03ctl"),
        ] {
            assert_eq!(
                validate_record(&rpc(flags, value)),
                Err(Error::Record { kind: RPC }),
                "{flags} {value:?}"
            );
        }
    }
    #[test]
    fn crc_and_truncated_records() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        for len in 1..8 {
            let b = [0; 8];
            let mut records = Records {
                bytes: &b[..len],
                offset: HEADER_LEN,
            };
            assert!(matches!(
                records.next(),
                Some(Err(Error::Framing { offset: HEADER_LEN }))
            ));
        }
        assert!(Note::parse(&[0; 32]).is_err());
    }

    fn region(depth: u32, ddr_len: u32) -> std::vec::Vec<u8> {
        let mut v = std::vec![1, 1, 1, 0, 1, 0, 1, 1];
        v.extend(65536u32.to_le_bytes());
        v.extend(ddr_len.to_le_bytes());
        v.extend(0x200u16.to_le_bytes());
        v.extend(128u16.to_le_bytes());
        v.extend(4u32.to_le_bytes());
        v.extend(depth.to_le_bytes());
        v.extend([0; 16]);
        v.extend([2, b'u', b'p', 3, b'u', b'3', b'2']);
        v
    }

    #[test]
    fn link_wake_checks_the_length_before_the_abi() {
        let good = LinkWake {
            required_caps: crate::wake::LATCHED_WAKE,
            offered_caps: crate::wake::LATCHED_WAKE,
            owner: 0,
            startup_doorbell: None,
        };
        let mut v = good.encode();
        assert_eq!(LinkWake::parse(&v), Ok(good));
        v[..2].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(LinkWake::parse(&v), Err(Error::WakeAbi { found: 2 }));
        for len in [2, 4, LinkWake::LEN - 1] {
            assert_eq!(
                LinkWake::parse(&v[..len]),
                Err(Error::Record { kind: LINK_WAKE }),
                "{len} bytes"
            );
        }
    }

    #[test]
    fn ring_size_overflow_is_rejected_not_wrapped() {
        // 128 + 2^30 * 16 wraps to 128 in 32-bit usize arithmetic.
        assert_eq!(crate::shm::ring_body_size(4, 1 << 30), None);
        assert_eq!(
            ShmRegion::parse(&region(1 << 30, 65536)).err(),
            Some(Error::Record { kind: SHM_REGION })
        );
        assert_eq!(crate::shm::ring_body_size(4, 4), Some(128 + 4 * 16));
        // The rounded element plus the 8-byte slot header overflows on its own.
        assert_eq!(crate::shm::ring_body_size(usize::MAX - 7, 1), None);
        let ok = region(16, 65536);
        assert_eq!(
            ShmRegion::parse(&ok).unwrap().storage(),
            Some((128 + 16 * 16, 128))
        );
    }

    /// `rp1:shm` is the node of all regions.
    #[test]
    fn a_region_may_not_be_named_shm() {
        let named = |name: &[u8]| {
            let mut v = region(16, 65536);
            v.truncate(44);
            v.push(name.len() as u8);
            v.extend(name);
            v.extend([3, b'u', b'3', b'2']);
            ShmRegion::parse(&v).map(|_| ())
        };
        assert_eq!(named(b"shm"), Err(Error::Record { kind: SHM_REGION }));
        for name in [&b"shm2"[..], b"sh", b"up"] {
            assert_eq!(named(name), Ok(()));
        }
    }

    #[test]
    fn shm_region_encodes_what_it_parses() {
        let ring = region(16, 65536);
        let parsed = ShmRegion::parse(&ring).unwrap();
        let mut out = [0xaa; 64];
        let n = parsed.encode(&mut out).unwrap();
        assert_eq!((n, parsed.encoded_len()), (ring.len(), ring.len()));
        assert_eq!(&out[..n], &ring[..]);
        assert_eq!(parsed.encode(&mut out[..n - 1]), None);
        let mut block = ring.clone();
        block[..8].copy_from_slice(&[3, 0, 2, 0, 1, 3, 1, 1]);
        block[16..20].fill(0);
        block[24..28].fill(0);
        block[28..36].copy_from_slice(&0x0123_4567_89ab_cdefu64.to_le_bytes());
        let parsed = ShmRegion::parse(&block).unwrap();
        assert_eq!(
            parsed.kind,
            ShmKind::Block {
                writer: Writer::Both
            }
        );
        let n = parsed.encode(&mut out).unwrap();
        assert_eq!(&out[..n], &block[..]);
        let long = "x".repeat(256);
        let named = ShmRegion {
            name: &long,
            ..parsed
        };
        assert_eq!(named.encode(&mut [0; 400]), None);
    }
}
