use crate::{
    Result,
    board::{BoardInstance, Kind},
};
use rp1_proto::note::{ShmArea, ShmKind, ShmRegion, Writer, ownership_kind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InputDeclaration {
    schema: Option<u32>,
    startup_doorbell: Option<u8>,
    board: String,
    clock: Clock,
    log: Option<Log>,
    stack: Stack,
    link_page: LinkPage,
    proc0: BTreeMap<String, toml::Value>,
    proc1: BTreeMap<String, toml::Value>,
    shm: Vec<Shm>,
    linux: Linux,
    services: Services,
    safety: Option<crate::safety::Safety>,
}
impl Default for InputDeclaration {
    fn default() -> Self {
        Self {
            schema: None,
            startup_doorbell: None,
            board: "rpi-cm5".into(),
            clock: Clock::default(),
            log: None,
            stack: Stack::default(),
            link_page: LinkPage::Kib16,
            proc0: BTreeMap::new(),
            proc1: BTreeMap::new(),
            shm: Vec::new(),
            linux: Linux::default(),
            services: Services::default(),
            safety: None,
        }
    }
}
/// A group name the generated udev rule can quote as is.
pub(crate) fn valid_uio_group(group: &str) -> bool {
    !group.is_empty()
        && group
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Normalized firmware declaration.
#[derive(Clone, Debug, Serialize)]
pub struct Declaration {
    pub schema: u32,
    /// Force-only IO_BANK0 pin for proc0 startup and the peer owner kick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_doorbell: Option<u8>,
    pub board: String,
    pub clock: Clock,
    pub log: Option<Log>,
    pub stack: Stack,
    pub link_page: LinkPage,
    pub proc0: Core,
    pub proc1: Core,
    pub shm: Vec<Shm>,
    pub linux: Linux,
    /// Omitted from the declaration hash when it is the default, so images that do not declare
    /// services keep their hash.
    #[serde(skip_serializing_if = "Services::is_default")]
    pub services: Services,
    /// `[safety]`: absent leaves the declaration's hash as it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety: Option<crate::safety::Safety>,
    #[serde(skip)]
    pub types: BTreeMap<String, TypeInfo>,
    /// The delivery fixture needs a host vector without starting shared memory.
    #[serde(skip)]
    pub(crate) delivery_fixture: bool,
    #[serde(skip)]
    pub(crate) lab: bool,
}
impl Default for Declaration {
    fn default() -> Self {
        Self {
            schema: 4,
            startup_doorbell: None,
            board: "rpi-cm5".into(),
            clock: Clock::default(),
            log: None,
            stack: Stack::default(),
            link_page: LinkPage::Kib16,
            proc0: Core::default(),
            proc1: Core::default(),
            shm: Vec::new(),
            linux: Linux::default(),
            services: Services::default(),
            safety: None,
            types: BTreeMap::new(),
            delivery_fixture: false,
            lab: false,
        }
    }
}
impl<'de> Deserialize<'de> for Declaration {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let input = InputDeclaration::deserialize(deserializer)?;
        Self::from_input(input).map_err(serde::de::Error::custom)
    }
}
impl Declaration {
    pub(crate) fn owned_instances(&self) -> impl Iterator<Item = &'static BoardInstance> + '_ {
        crate::board::INSTANCES.iter().filter(|i| {
            self.proc0.instances.contains_key(i.name)
                || self.proc1.instances.contains_key(i.name)
                || (self.log.is_some() && i.name == "uart0")
        })
    }

    fn from_input(input: InputDeclaration) -> Result<Self> {
        match input.schema {
            None | Some(4) => {}
            Some(_) => return Err("E0: omit schema or set schema = 4".into()),
        }
        Ok(Self {
            schema: 4,
            startup_doorbell: input.startup_doorbell,
            board: input.board,
            clock: input.clock,
            log: input.log,
            stack: input.stack,
            link_page: input.link_page,
            proc0: Core::parse(input.proc0, "proc0")?,
            proc1: Core::parse(input.proc1, "proc1")?,
            shm: input.shm,
            linux: input.linux,
            services: input.services,
            safety: input.safety,
            types: BTreeMap::new(),
            delivery_fixture: false,
            lab: false,
        })
    }

    pub(crate) fn has_link_wake(&self) -> bool {
        self.delivery_fixture || !self.shm.is_empty() || self.startup_doorbell.is_some()
    }

    pub(crate) fn wake_config(&self, shm: &ShmLayout<'_>) -> Option<rp1_proto::note::LinkWake> {
        let startup = self
            .startup_doorbell
            .map_or(0, |_| rp1_proto::wake::STARTUP_WAKE);
        let credit = if self.credit_wake()
            && shm
                .regions
                .iter()
                .any(|region| region.spec.uses_credit(region.rpc))
        {
            rp1_proto::wake::CREDIT_WAKE
        } else {
            0
        };
        self.has_link_wake().then(|| rp1_proto::note::LinkWake {
            required_caps: rp1_proto::wake::LATCHED_WAKE | startup | credit,
            offered_caps: rp1_proto::wake::IRQ_RPC_CAPS | startup | credit,
            owner: u8::from(self.proc1.host_irq),
            startup_doorbell: self.startup_doorbell,
        })
    }

    pub(crate) fn credit_wake(&self) -> bool {
        !self.delivery_fixture
    }

    /// Warnings emitted by build.rs; also available to manifest inspection tools.
    pub fn warnings(&self) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        if !self.linux.kept().contains_key("uart1") {
            warnings.push("linux.keep omits uart1: GPIO 0/1 are available to RP1 on rpi-cm5");
        }
        if let Some(safety) = &self.safety {
            warnings.extend(safety.warnings());
        }
        warnings
    }
    /// SHA-256 of the declaration, recorded in the note's FIRMWARE record.
    pub fn declaration_hash(&self) -> Result<[u8; 32]> {
        Ok(Sha256::digest(toml::to_string(self)?.as_bytes()).into())
    }
}
/// `[package.metadata.rp1.services]`: which core runs each platform service.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Services {
    /// The platform (clocks, PCIe endpoint). Only `"proc0"` today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scmi: Option<Scmi>,
}
impl Services {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
/// `services.scmi = { core = "proc0" | "proc1", priority = 6 | 7 }`: the core that serves Linux's
/// SCMI clock requests and the priority of its line (and of proc0's relay when proc1 serves).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Scmi {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}
/// The SCMI priority when the declaration does not name one.
pub const DEFAULT_SCMI_PRIORITY: u8 = 6;
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clock {
    pub authority: ClockAuthority,
    pub clk_sys_hz: Option<u32>,
}
/// `clock.authority`: who holds RP1's clocks. RP1 holds them and serves Linux's requests over
/// SCMI. `"linux"` is refused when the declaration is read: the rpi-cm5 board DTB routes RP1's
/// clocks through SCMI with clk-rp1 disabled, and the overlay cannot hand them back to Linux.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClockAuthority {
    #[default]
    Rp1,
}
impl<'de> Deserialize<'de> for ClockAuthority {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;
        match String::deserialize(d)?.as_str() {
            "rp1" => Ok(Self::Rp1),
            "linux" => Err(D::Error::custom(
                "clock.authority = \"linux\" is not supported: the rpi-cm5 board DTB routes RP1's clocks through SCMI, which RP1 serves; use \"rp1\"",
            )),
            other => Err(D::Error::custom(format!(
                "clock.authority must be \"rp1\", not {other:?}"
            ))),
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Log {
    pub sink: String,
    pub baudrate: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Stack {
    pub proc0: StackSize,
    pub proc1: StackSize,
}
/// `stack.procN`: the user stack in bytes, written as a byte count (`"2048"`) or in KiB
/// (`"4KiB"`). Read from a string only and written back as the same string, so the
/// declaration hash keeps the declared spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackSize {
    text: String,
    bytes: usize,
}
impl StackSize {
    /// The size of this spelling, or None.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = match text.strip_suffix("KiB") {
            Some(kib) => digits(kib)?.checked_mul(1024)?,
            None => digits(text)?,
        };
        Some(Self {
            text: text.into(),
            bytes,
        })
    }
    /// The declared size in bytes.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    /// The declaration's spelling.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}
fn digits(text: &str) -> Option<usize> {
    text.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}
impl Serialize for StackSize {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}
impl<'de> Deserialize<'de> for StackSize {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid stack size {text:?}, expected bytes such as \"2048\" or KiB such as \"4KiB\""
            ))
        })
    }
}
keyword! {
    /// `link_page`: the size of the link page. v0.1 has the one size.
    pub enum LinkPage {
        Kib16 = "16KiB",
    }
}
/// Default stack of each core for the user's code, in bytes. A declared `stack.proc0` or
/// `stack.proc1` replaces it.
pub const DEFAULT_STACK: usize = 2048;
/// Stack that rp1-build always adds to proc0's user stack, declared or default, for the platform
/// handlers, which run on proc0's MSP on top of the user's code.
/// The linker gets it as `__stack_margin0`. `stack-paths` bounds IRQ57, a nested configurable
/// fault, IRQ53, HardFault and their exception frames (plus a non-default NMI, if installed).
/// It fails an image whose bound exceeds the margin.
pub const PLATFORM_STACK_MARGIN: usize = 768;
/// proc0's default stack: [`DEFAULT_STACK`] plus [`PLATFORM_STACK_MARGIN`].
pub const DEFAULT_STACK_PROC0: usize = DEFAULT_STACK + PLATFORM_STACK_MARGIN;
const _: () =
    assert!(PLATFORM_STACK_MARGIN.is_multiple_of(256) && DEFAULT_STACK_PROC0.is_multiple_of(8));

impl Default for Stack {
    fn default() -> Self {
        let size = StackSize {
            text: DEFAULT_STACK.to_string(),
            bytes: DEFAULT_STACK,
        };
        Self {
            proc0: size.clone(),
            proc1: size,
        }
    }
}
pub use crate::board::{Gpiomem, Linux, OnConflict};
pub use crate::declaration::{
    Core, DmaChannels, DmaPool, Heartbeat, I2cPins, Instance, PioSelection, PwmPins, SpiPins,
    UartPins,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Shm {
    pub name: String,
    pub kind: EndpointKind,
    pub core: CoreId,
    pub message: Option<String>,
    pub reply: Option<String>,
    #[serde(rename = "type")]
    pub block_type: Option<String>,
    pub direction: Option<Direction>,
    pub depth: Option<Directional<u32>>,
    pub notify: Option<Directional<Notify>>,
    pub overflow: Option<Overflow>,
    pub placement: Option<Placement>,
    pub writer: Option<BlockWriter>,
    pub linux_map: Option<LinuxMap>,
}
/// Declares a declaration value that is one of a fixed set of strings. It is read from a TOML
/// string only (serde's derive would also accept a single-key table such as `{ irq = {} }`), an
/// unknown string is refused with serde's message naming the allowed values, and it is written
/// back as the same string, so the declaration hash does not depend on the type.
macro_rules! keyword {
    ($(#[$meta:meta])* pub enum $name:ident { $($variant:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant,)+
        }
        impl $name {
            const NAMES: &'static [&'static str] = &[$($text),+];
            /// The declaration's spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                match <String as serde::Deserialize>::deserialize(d)?.as_str() {
                    $($text => Ok(Self::$variant),)+
                    other => Err(serde::de::Error::unknown_variant(other, Self::NAMES)),
                }
            }
        }
    };
}
pub(crate) use keyword;
keyword! {
    /// `shm.kind`. A channel or RPC expands to two rings, `<name>-dn` and `<name>-up`.
    pub enum EndpointKind {
        Ring = "ring",
        Block = "block",
        Channel = "channel",
        Rpc = "rpc",
    }
}
keyword! {
    /// An RP1 core, as declarations name it (`"proc0"`, `"proc1"`).
    pub enum CoreId {
        Proc0 = "proc0",
        Proc1 = "proc1",
    }
}
impl CoreId {
    /// 0 for proc0, 1 for proc1.
    pub fn index(self) -> usize {
        match self {
            Self::Proc0 => 0,
            Self::Proc1 => 1,
        }
    }
}
/// A TIMER alarm, as declarations name it (`"ALARM0"` to `"ALARM3"`). Read from a string only
/// and written back as the same string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Alarm(u8);
impl Alarm {
    const NAMES: &'static [&'static str] = &["ALARM0", "ALARM1", "ALARM2", "ALARM3"];

    /// The alarm of this name, or None.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::NAMES
            .iter()
            .position(|n| *n == name)
            .map(|n| Self(n as u8))
    }
    /// The alarm's number, 0 to 3.
    pub fn number(self) -> u8 {
        self.0
    }
    /// The declaration's spelling.
    pub fn as_str(self) -> &'static str {
        Self::NAMES[usize::from(self.0)]
    }
    /// The HAL token type of the alarm.
    pub fn hal_type(self) -> String {
        format!("::rp1_hal::timer::Alarm<{}>", self.0)
    }
}
impl std::fmt::Display for Alarm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
impl Serialize for Alarm {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}
impl<'de> Deserialize<'de> for Alarm {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Self::from_name(&name).ok_or_else(|| serde::de::Error::unknown_variant(&name, Self::NAMES))
    }
}
keyword! {
    /// `shm.direction` of a ring.
    pub enum Direction {
        Rp1ToLinux = "rp1-to-linux",
        LinuxToRp1 = "linux-to-rp1",
    }
}
keyword! {
    /// `shm.notify` of a ring: whether the reader is woken by an interrupt or polls.
    pub enum Notify {
        Poll = "poll",
        Irq = "irq",
    }
}
keyword! {
    /// `shm.overflow` of a ring: what a push into a full ring does.
    pub enum Overflow {
        Reject = "reject",
        Overwrite = "overwrite",
    }
}
keyword! {
    /// `shm.placement` of a ring. Rings live with their reader; placing them all in Linux
    /// memory is not implemented.
    pub enum Placement {
        ReaderLocal = "reader-local",
    }
}
keyword! {
    /// `shm.writer` of a block.
    pub enum BlockWriter {
        Rp1 = "rp1",
        Linux = "linux",
        Both = "both",
    }
}
impl From<BlockWriter> for Writer {
    fn from(writer: BlockWriter) -> Self {
        match writer {
            BlockWriter::Rp1 => Self::Rp1,
            BlockWriter::Linux => Self::Linux,
            BlockWriter::Both => Self::Both,
        }
    }
}
keyword! {
    /// `shm.linux_map`: how Linux maps the region. Cached mappings are not supported.
    pub enum LinuxMap {
        Uncached = "uncached",
    }
}
/// A setting shared by both directions, or set separately for each ring.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum Directional<T> {
    Shared(T),
    PerDirection(Directions<T>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Directions<T> {
    pub dn: T,
    pub up: T,
}

/// A table is the per-direction form; anything else is the one value for both rings, so an
/// invalid value is reported with the error of `T` (which names the allowed values).
impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Directional<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;
        let value = toml::Value::deserialize(d)?;
        if value.is_table() {
            value.try_into().map(Self::PerDirection)
        } else {
            value.try_into().map(Self::Shared)
        }
        .map_err(D::Error::custom)
    }
}

impl<T> Directional<T> {
    fn shared(&self) -> Option<&T> {
        match self {
            Self::Shared(value) => Some(value),
            Self::PerDirection(_) => None,
        }
    }

    fn pair(&self) -> (&T, &T) {
        match self {
            Self::Shared(value) => (value, value),
            Self::PerDirection(d) => (&d.dn, &d.up),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Pair {
    Channel,
    Rpc,
}

const SHM_NAME_MAX: usize = 24;
const PAIR_NAME_MAX: usize = SHM_NAME_MAX - "-dn".len();

impl Shm {
    fn pair(&self) -> Option<Pair> {
        match self.kind {
            EndpointKind::Channel => Some(Pair::Channel),
            EndpointKind::Rpc => Some(Pair::Rpc),
            EndpointKind::Ring | EndpointKind::Block => None,
        }
    }

    fn expand(&self) -> Result<Vec<Cow<'_, Shm>>> {
        let Some(pair) = self.pair() else {
            if self.reply.is_some()
                || self.depth.as_ref().is_some_and(|d| d.shared().is_none())
                || self.notify.as_ref().is_some_and(|n| n.shared().is_none())
            {
                return Err("reply and per-direction settings require a channel or rpc".into());
            }
            return Ok(vec![Cow::Borrowed(self)]);
        };
        if self.direction.is_some()
            || self.overflow.is_some()
            || self.writer.is_some()
            || self.block_type.is_some()
            || self.placement.is_some()
        {
            return Err(
                "channel and rpc forbid direction, overflow, writer, type and placement".into(),
            );
        }
        let message = self
            .message
            .as_ref()
            .ok_or("channel and rpc require message")?;
        let reply = self.reply.as_ref().ok_or("channel and rpc require reply")?;
        let depth = self.depth.as_ref().ok_or("channel and rpc require depth")?;
        if pair == Pair::Rpc && depth.shared().is_none() {
            return Err("rpc requires a common integer depth".into());
        }
        let (dn, up) = depth.pair();
        let (dn_notify, up_notify) = self.notify.as_ref().map_or((None, None), |n| {
            let (dn, up) = n.pair();
            (Some(*dn), Some(*up))
        });
        let ring = |suffix, direction, message: &String, depth, notify: Option<Notify>| {
            Cow::Owned(Shm {
                name: format!("{}-{suffix}", self.name),
                kind: EndpointKind::Ring,
                direction: Some(direction),
                message: Some(message.clone()),
                reply: None,
                depth: Some(Directional::Shared(depth)),
                notify: notify.map(Directional::Shared),
                ..self.clone()
            })
        };
        Ok(vec![
            ring("dn", Direction::LinuxToRp1, message, *dn, dn_notify),
            ring("up", Direction::Rp1ToLinux, reply, *up, up_notify),
        ])
    }

    fn uses_credit(&self, rpc: bool) -> bool {
        rp1_proto::shm::wake::uses_credit(
            self.notify() == Some(Notify::Irq),
            self.overflow == Some(Overflow::Overwrite),
            rpc,
        )
    }

    fn depth(&self) -> Option<u32> {
        self.depth.as_ref().and_then(Directional::shared).copied()
    }

    fn notify(&self) -> Option<Notify> {
        self.notify.as_ref().and_then(Directional::shared).copied()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TypeInfo {
    pub size: usize,
    pub id: u64,
}
impl TypeInfo {
    pub const fn of<T: rp1_proto::Message>() -> Self {
        Self {
            size: std::mem::size_of::<T>(),
            id: T::TYPE_ID,
        }
    }
}
pub struct Region<'a> {
    pub spec: Cow<'a, Shm>,
    rpc: bool,
    pub ty: TypeInfo,
    pub ddr_offset: u32,
    pub ddr_len: u32,
    pub sram_offset: u16,
    pub sram_len: u16,
}
pub(crate) struct ShmLayout<'a> {
    pub area: ShmArea,
    pub regions: Vec<Region<'a>>,
    pub endpoints: Vec<Endpoint<'a>>,
}

pub(crate) struct Endpoint<'a> {
    pub name: &'a str,
    pub first: usize,
    pub pair: Option<Pair>,
}

pub const SCMI_OFFSET: usize = 0x17c0; // Existing scmi_linux.dtb shmem at SRAM + 0xd7c0.
pub const SRAM_ALLOC_START: usize = rp1_proto::wire::REGION_START;
pub const fn align(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

/// HAL type of a canonical peripheral name (`UART1`, `I2C1`, `ADC`, `TIMER.ALARM0`), from the
/// board instance table. Non-canonical spellings such as `TIMER.ALARM00` or `UART+1` would
/// name the same block twice and are rejected.
pub fn peripheral_type(p: &str) -> Result<String> {
    Ok(match peripheral(p)? {
        Peripheral::Alarm(alarm) => alarm.hal_type(),
        Peripheral::Instance(i) => match i.kind {
            Kind::Uart => format!("::rp1_hal::uart::Token<{}>", i.number),
            Kind::I2c => format!("::rp1_hal::i2c::Token<{}>", i.number),
            Kind::Spi => format!("::rp1_hal::spi::Token<{}>", i.number),
            Kind::Adc => "::rp1_hal::adc::Token".into(),
            Kind::Pwm => format!("::rp1_hal::pwm::Token<{}>", i.number),
            Kind::Dma => "::rp1_hal::dma::Token".into(),
            Kind::Pio => "PioParts".into(),
        },
    })
}
/// OWNERSHIP kind and id of a canonical peripheral name: an alarm's number, or the board
/// instance's block.
pub fn peripheral_id(p: &str) -> Result<(u8, u16)> {
    Ok(match peripheral(p)? {
        Peripheral::Alarm(alarm) => (ownership_kind::TIMER_ALARM, u16::from(alarm.number())),
        Peripheral::Instance(i) => (ownership_kind::BLOCK, i.block as u16),
    })
}
enum Peripheral {
    Alarm(Alarm),
    Instance(&'static BoardInstance),
}
/// The alarm or board instance of a canonical peripheral name.
fn peripheral(p: &str) -> Result<Peripheral> {
    if let Some(alarm) = p.strip_prefix("TIMER.").and_then(Alarm::from_name) {
        return Ok(Peripheral::Alarm(alarm));
    }
    let name = p.to_ascii_lowercase();
    let canonical = p == name.to_ascii_uppercase();
    match crate::board::find_instance(&name).filter(|_| canonical) {
        Some(i) => Ok(Peripheral::Instance(i)),
        None => Err(crate::board::undeclarable(&name)
            .filter(|_| canonical)
            .unwrap_or_else(|| format!("unknown or unsupported peripheral '{p}'"))
            .into()),
    }
}
/// rpi-cm5: RESETS bits (bank 0, 1, 2) of the RP1 blocks Linux owns unless the image declares
/// them (rp1_hal::linux_blocks::ALLOWED): ADC, AUDIO_OUT, DMA, DMA_TICK, ETH_IP, I2C0..6,
/// I2S0..2, PADS_ETH | PWM0/1, SPI0..8, SYS_RIO1/2, UART0..5 | USBHOST0/1, VBUSCTRL.
pub const BOARD_LINUX_RESETS: [u32; 3] = [
    1 | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (0x7f << 7) | (0x7 << 14) | (1 << 25),
    (0x3 << 4) | (0x1ff << 10) | (0x3 << 20) | (0x3f << 26),
    0x7,
];
impl Declaration {
    /// [`BOARD_LINUX_RESETS`] without the UARTs, I2Cs, SPIs, PWM and ADC the image declares (and UART0
    /// with `log`): rp1-hal releases these for Linux. Declared ADC/PWM blocks also make rp1-hal hold
    /// their functional clocks (`rp1_hal::linux_blocks::LinuxBlocks::held_clocks`).
    pub fn linux_resets(&self) -> [u32; 3] {
        let mut r = BOARD_LINUX_RESETS;
        for i in self.owned_instances() {
            r[i.reset_bank] &= !i.reset_mask;
        }
        r
    }
    /// The whole stack of `core`: the declared (or default) user stack, plus
    /// [`Self::stack_margin`].
    pub fn stack_size(&self, core: usize) -> Result<usize> {
        let user = if core == 0 {
            &self.stack.proc0
        } else {
            &self.stack.proc1
        }
        .bytes();
        let margin = self.stack_margin(core);
        let n = user.checked_add(margin).ok_or("stack overflow")?;
        if user == 0 || n > 8192 || user % 8 != 0 {
            return Err(if margin != 0 {
                format!(
                    "stack.proc{core} must be 8-byte aligned and, with the 768 B platform margin, within 8 KiB"
                )
            } else {
                "stack must be 8-byte aligned and within 8 KiB".to_string()
            }
            .into());
        }
        Ok(n)
    }
    /// The platform's part of `core`'s stack, [`PLATFORM_STACK_MARGIN`] or 0: always on proc0
    /// (platform handlers, and IRQ57 as the server or the relay), and on proc1 when it serves
    /// SCMI (its server line nests under the user's code as IRQ57 does on proc0).
    pub fn stack_margin(&self, core: usize) -> usize {
        if core == 0 || self.scmi_core() == 1 {
            PLATFORM_STACK_MARGIN
        } else {
            0
        }
    }
    /// The core that serves SCMI: 0 (the default) or 1.
    pub fn scmi_core(&self) -> usize {
        self.services
            .scmi
            .as_ref()
            .and_then(|s| s.core)
            .map_or(0, CoreId::index)
    }
    /// The priority of the SCMI line: 6 (the default) or 7.
    pub fn scmi_priority(&self) -> u8 {
        self.services
            .scmi
            .as_ref()
            .and_then(|s| s.priority)
            .unwrap_or(DEFAULT_SCMI_PRIORITY)
    }
    /// The refusals of `services` (docs/declaration-and-note.md §1.3.3).
    fn validate_services(&self) -> Result<()> {
        if let Some(platform) = self.services.platform.as_deref()
            && platform != "proc0"
        {
            return Err(if platform == "proc1" {
                "E4: services.platform = \"proc1\" is not supported yet: the platform runs on proc0"
                    .to_string()
            } else {
                format!("E0: services.platform must be \"proc0\", not {platform:?}")
            }
            .into());
        }
        let Some(scmi) = &self.services.scmi else {
            return Ok(());
        };
        if let Some(priority) = scmi.priority
            && !matches!(priority, 6 | 7)
        {
            return Err(format!(
                "E0: services.scmi.priority must be 6 (the default) or 7, not {priority}: 2-5 are the control, device and doorbell priorities that preempt SCMI"
            )
            .into());
        }
        if self.scmi_core() == 1 && self.proc0.wait_timer.is_none() {
            return Err(
                "E5: services.scmi core = \"proc1\" needs proc0.wait_timer: proc0's start waits for proc1's server with it"
                    .into(),
            );
        }
        if self.scmi_core() == 1 && self.proc1.wait_timer.is_none() {
            return Err(
                "E5: services.scmi core = \"proc1\" needs proc1.wait_timer: proc1's start bounds its waits for proc0 with it"
                    .into(),
            );
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        if self.board != "rpi-cm5" || self.schema != 4 {
            return Err("unsupported schema or board".into());
        }
        self.validate_services()?;
        if self.owned_instances().any(|i| i.kind == Kind::Pio)
            && self.linux.gpiomem != crate::board::Gpiomem::Disable
        {
            return Err("E4: PIO requires linux.gpiomem = disable".into());
        }
        if self.clock.clk_sys_hz.is_some_and(|h| h != 200_000_000) {
            return Err("v0.1 supports only 200 MHz clk_sys".into());
        }
        self.stack_size(0)?;
        self.stack_size(1)?;
        crate::driver_irq::dma_irq_owner(self)?;
        self.validate_ownership()?;
        if let Some(safety) = &self.safety {
            safety.table(self)?;
        }
        let vector_owner = self.proc0.host_irq || self.proc1.host_irq;
        if vector_owner && !self.has_link_wake() {
            return Err("host_irq requires a declared link".into());
        }
        if self.has_link_wake() && !vector_owner {
            return Err("IRQ link requires host_irq = true on its vector owner".into());
        }
        if self.startup_doorbell.is_some() {
            if self.delivery_fixture || self.proc0.wait_timer.is_none() {
                return Err("startup_doorbell requires the IRQ link and proc0.wait_timer".into());
            }
        } else if self.has_link_wake() && self.credit_wake() {
            return Err("IRQ link requires startup_doorbell and proc0.wait_timer".into());
        }
        let mut names = BTreeSet::new();
        let mut region_count = 0;
        for r in &self.shm {
            let b = r.name.as_bytes();
            let max_len = if r.pair().is_some() {
                PAIR_NAME_MAX
            } else {
                SHM_NAME_MAX
            };
            if b.is_empty()
                || b.len() > max_len
                || !b[0].is_ascii_lowercase()
                || !b
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
                || !names.insert(&r.name)
            {
                return Err("invalid or duplicate shm name".into());
            }
            // Names of the overlay's own UIO nodes, present or reserved. A region of the same
            // name would add a second `rp1:<name>` node, and Linux-side init fails on duplicates,
            // or it would get a read-only node's mode.
            if rp1_proto::uio::BUILTIN.contains(&r.name.as_str()) {
                return Err(
                    format!("shm name {} is reserved for a built-in UIO node", r.name).into(),
                );
            }
            let regions = self.expand_regions(r)?;
            region_count += regions.len();
            if region_count > 32 {
                return Err("v0.1 supports at most 32 shm regions".into());
            }
            for region in regions {
                self.validate_region(&region, r.pair() == Some(Pair::Rpc))?;
            }
        }
        if !valid_uio_group(&self.linux.uio_group) {
            return Err("invalid UIO group".into());
        }
        Ok(())
    }
    fn expand_regions<'a>(&self, endpoint: &'a Shm) -> Result<Vec<Cow<'a, Shm>>> {
        let mut regions = endpoint.expand()?;
        if self.has_link_wake() {
            for r in &mut regions {
                if r.kind == EndpointKind::Ring && r.notify.is_none() {
                    r.to_mut().notify = Some(Directional::Shared(Notify::Irq));
                }
            }
        }
        Ok(regions)
    }

    fn validate_region(&self, r: &Shm, rpc: bool) -> Result<()> {
        match r.kind {
            EndpointKind::Ring => {
                if r.message.is_none()
                    || r.block_type.is_some()
                    || r.writer.is_some()
                    || r.direction.is_none()
                {
                    return Err("ring requires message and direction; no type or writer".into());
                }
                if !r
                    .depth()
                    .is_some_and(|d| d.is_power_of_two() && d <= (1 << 30))
                {
                    return Err("ring depth must be a power of two <= 2^30".into());
                }
                match r.notify() {
                    None | Some(Notify::Poll) => {}
                    // RP1 -> Linux: the producing core raises `rp1:irq`, so it must own the
                    // host interrupt. Linux -> RP1: Linux raises the owning core's doorbell.
                    Some(Notify::Irq) => {
                        let owner = match r.core {
                            CoreId::Proc0 => &self.proc0,
                            CoreId::Proc1 => &self.proc1,
                        };
                        let credit = self.credit_wake() && r.uses_credit(rpc);
                        if credit && (!owner.host_irq || owner.doorbell.is_none()) {
                            return Err(format!(
                                "notify=irq on reject ring {} requires {}.host_irq and {}.doorbell for credit",
                                r.name, r.core, r.core
                            ).into());
                        }
                        if r.direction == Some(Direction::Rp1ToLinux) && !owner.host_irq {
                            return Err(format!(
                                "notify=irq on ring {} requires {}.host_irq = true \
                                     (the producing core raises rp1:irq)",
                                r.name, r.core
                            )
                            .into());
                        }
                        if r.direction == Some(Direction::LinuxToRp1) && owner.doorbell.is_none() {
                            return Err(format!(
                                "notify=irq on ring {} requires {}.doorbell \
                                     (Linux raises the reading core's doorbell)",
                                r.name, r.core
                            )
                            .into());
                        }
                    }
                }
            }
            EndpointKind::Block => {
                if r.block_type.is_none()
                    || r.message.is_some()
                    || r.direction.is_some()
                    || r.depth.is_some()
                    || r.notify.is_some()
                    || r.overflow.is_some()
                    || r.placement.is_some()
                    || r.writer.is_none()
                {
                    return Err(
                        "block requires type and writer; ring-only fields are forbidden".into(),
                    );
                }
            }
            // `expand` turned these into their two rings.
            EndpointKind::Channel | EndpointKind::Rpc => {
                unreachable!("channel and rpc are expanded into rings")
            }
        }
        Ok(())
    }

    pub fn regions(&self) -> Result<Vec<Region<'_>>> {
        Ok(self.shm_layout()?.regions)
    }

    pub fn ddr_size(&self) -> Result<u32> {
        Ok(self.shm_layout()?.area.size)
    }

    pub(crate) fn shm_layout(&self) -> Result<ShmLayout<'_>> {
        let mut ddr = rp1_proto::shm::HEADER_REGION_SIZE;
        let sram_start = SRAM_ALLOC_START;
        let ceiling = if self.lab {
            rp1_proto::lab::START
        } else {
            rp1_proto::LINK_LEN
        };
        let mut sram = sram_start;
        let mut regions = Vec::new();
        let mut endpoints = Vec::with_capacity(self.shm.len());
        for logical in &self.shm {
            endpoints.push(Endpoint {
                name: &logical.name,
                first: regions.len(),
                pair: logical.pair(),
            });
            for r in self.expand_regions(logical)? {
                let name = r.message.as_ref().or(r.block_type.as_ref()).unwrap();
                let ty=*self.types.get(name).ok_or_else(||format!("type {name} missing: register it in the configure_messages list or use configure_with_types with TypeInfo::of::<T>() in build.rs"))?;
                if ty.size == 0
                    || ty.size > rp1_proto::SHM_MAX as usize - 8
                    || (r.kind == EndpointKind::Ring && ty.size > 65535)
                {
                    return Err("invalid message size (ring <= 65535, block < 16 MiB)".into());
                }
                let slot = 8usize
                    .checked_add(align(ty.size, 8))
                    .ok_or("slot overflow")?;
                let (ddr_len, sram_len) = if r.kind == EndpointKind::Block {
                    (slot, 0)
                } else {
                    let body = (r.depth().unwrap() as usize)
                        .checked_mul(slot)
                        .and_then(|n| n.checked_add(128))
                        .ok_or("ring size overflow")?;
                    if r.direction == Some(Direction::Rp1ToLinux) {
                        (body, 128)
                    } else {
                        (128, body)
                    }
                };
                sram = align(sram, 64);
                let end = sram.checked_add(sram_len).ok_or("SRAM size overflow")?;
                if sram < SCMI_OFFSET + 256 && end > SCMI_OFFSET {
                    sram = align(SCMI_OFFSET + 256, 64);
                }
                if sram.checked_add(sram_len).is_none_or(|end| end > ceiling) {
                    return Err(
                        "link page SRAM budget exceeded (SCMI and ABI reservation excluded)".into(),
                    );
                }
                let ddr_len = align(ddr_len, 65536);
                regions.push(Region {
                    spec: r,
                    rpc: logical.pair() == Some(Pair::Rpc),
                    ty,
                    ddr_offset: u32::try_from(ddr)?,
                    ddr_len: u32::try_from(ddr_len)?,
                    sram_offset: if sram_len == 0 {
                        0
                    } else {
                        u16::try_from(sram)?
                    },
                    sram_len: u16::try_from(sram_len)?,
                });
                ddr = ddr.checked_add(ddr_len).ok_or("DDR overflow")?;
                if ddr > 0x0100_0000 {
                    return Err("DDR exceeds rpi-cm5 reserved window (16 MiB)".into());
                }
                sram += sram_len;
            }
        }
        let area = ShmArea {
            size: align(ddr, 0x10_0000) as u32,
            handoff: rp1_proto::HANDOFF,
            sram_end: regions
                .iter()
                .rfind(|r| r.sram_len != 0)
                .map_or(sram_start as u16, |r| r.sram_offset + r.sram_len),
            phys: rp1_proto::SHM_PHYS,
        };
        Ok(ShmLayout {
            area,
            regions,
            endpoints,
        })
    }
}

impl Region<'_> {
    pub(crate) fn receives_doorbell(&self, core: u8, credit: bool) -> bool {
        self.core() == core + 1
            && self.spec.notify() == Some(Notify::Irq)
            && (self.spec.direction == Some(Direction::LinuxToRp1)
                || (credit && self.spec.uses_credit(self.rpc)))
    }

    pub(crate) fn wire(&self) -> Result<ShmRegion<'_>> {
        let spec = &self.spec;
        let kind = match (spec.direction, spec.writer) {
            (Some(Direction::Rp1ToLinux), _) => ShmKind::RingToLinux,
            (Some(Direction::LinuxToRp1), _) => ShmKind::RingToRp1,
            (None, Some(writer)) => ShmKind::Block {
                writer: writer.into(),
            },
            (None, None) => return Err("invalid SHM direction or writer".into()),
        };
        Ok(ShmRegion {
            kind,
            core: self.core(),
            notify_irq: spec.notify() == Some(Notify::Irq),
            overwrite: spec.overflow == Some(Overflow::Overwrite),
            ddr_offset: self.ddr_offset,
            ddr_len: self.ddr_len,
            sram_offset: self.sram_offset,
            sram_len: self.sram_len,
            elem_size: self.ty.size as u32,
            depth: spec.depth().unwrap_or(0),
            type_id: self.ty.id,
            name: &spec.name,
            type_name: spec
                .message
                .as_deref()
                .or(spec.block_type.as_deref())
                .unwrap(),
        })
    }

    pub(crate) fn core(&self) -> u8 {
        self.spec.core.index() as u8 + 1
    }
}
