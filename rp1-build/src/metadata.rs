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
    link_wake: Option<String>,
    startup_doorbell: Option<u8>,
    board: String,
    clock: Clock,
    log: Option<Log>,
    stack: Stack,
    link_page: String,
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
            link_wake: None,
            startup_doorbell: None,
            board: "rpi-cm5".into(),
            clock: Clock::default(),
            log: None,
            stack: Stack::default(),
            link_page: "16KiB".into(),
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

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkWakeProfile {
    Irq,
    Legacy,
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    DeliveryFixture,
}

/// Normalized firmware declaration.
#[derive(Clone, Debug, Serialize)]
pub struct Declaration {
    pub schema: u32,
    pub link_wake: LinkWakeProfile,
    /// Force-only IO_BANK0 pin for proc0 startup and the peer owner kick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_doorbell: Option<u8>,
    pub board: String,
    pub clock: Clock,
    pub log: Option<Log>,
    pub stack: Stack,
    pub link_page: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dma_irq_fixture: Option<u8>,
    /// Generate the lab probe `__map_for_probe` (`__configure_with_probe`).
    #[serde(skip)]
    pub(crate) map_probe: bool,
}
impl Default for Declaration {
    fn default() -> Self {
        Self {
            schema: 3,
            link_wake: LinkWakeProfile::Irq,
            startup_doorbell: None,
            board: "rpi-cm5".into(),
            clock: Clock::default(),
            log: None,
            stack: Stack::default(),
            link_page: "16KiB".into(),
            proc0: Core::default(),
            proc1: Core::default(),
            shm: Vec::new(),
            linux: Linux::default(),
            services: Services::default(),
            safety: None,
            types: BTreeMap::new(),
            dma_irq_fixture: None,
            map_probe: false,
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
            None | Some(3) => {}
            Some(2) => return Err(
                "E0: schema 2 was removed; omit schema or set schema = 3. For IRQ links add startup_doorbell and proc0.wait_timer; select link_wake = \"legacy\" only for an explicit legacy wire"
                    .into(),
            ),
            Some(_) => return Err("E0: omit schema or set schema = 3".into()),
        }
        let link_wake = match input.link_wake.as_deref() {
            None | Some("irq") => LinkWakeProfile::Irq,
            Some("legacy") => LinkWakeProfile::Legacy,
            Some(_) => {
                return Err("E0: link_wake must be \"irq\" (the default) or \"legacy\"".into());
            }
        };
        Ok(Self {
            schema: 3,
            link_wake,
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
            dma_irq_fixture: None,
            map_probe: false,
        })
    }

    pub(crate) fn has_link_wake(&self) -> bool {
        match self.link_wake {
            LinkWakeProfile::Irq => !self.shm.is_empty() || self.startup_doorbell.is_some(),
            #[cfg(feature = "test-hooks")]
            LinkWakeProfile::DeliveryFixture => true,
            _ => false,
        }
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
        matches!(self.link_wake, LinkWakeProfile::Irq)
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
    pub core: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}
/// The SCMI priority when the declaration does not name one.
pub const DEFAULT_SCMI_PRIORITY: u8 = 6;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clock {
    pub authority: String,
    pub clk_sys_hz: Option<u32>,
}
impl Default for Clock {
    fn default() -> Self {
        Self {
            authority: "rp1".into(),
            clk_sys_hz: None,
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
    pub proc0: String,
    pub proc1: String,
}
/// Default stack of each core for the user's code, in bytes. A declared `stack.proc0` or
/// `stack.proc1` replaces it.
pub const DEFAULT_STACK: usize = 2048;
/// Stack that rp1-build always adds to proc0's user stack, declared or default, for the platform
/// handlers (IRQ57, IRQ53, HardFault), which run on proc0's MSP on top of the user's code:
/// `roundup(S_plat, 256)`, with `S_plat = H57 + Hfault + H53 + Hhard + 4 * 36` (a fault on
/// IRQ57's frame, IRQ53 and a HardFault on top; 36 B per exception frame). The linker script gets it as `__stack_margin0`, and `stack-paths` fails an
/// image whose `S_plat` exceeds that symbol.
pub const PLATFORM_STACK_MARGIN: usize = 768;
/// proc0's default stack: [`DEFAULT_STACK`] plus [`PLATFORM_STACK_MARGIN`].
pub const DEFAULT_STACK_PROC0: usize = DEFAULT_STACK + PLATFORM_STACK_MARGIN;
const _: () =
    assert!(PLATFORM_STACK_MARGIN.is_multiple_of(256) && DEFAULT_STACK_PROC0.is_multiple_of(8));

impl Default for Stack {
    fn default() -> Self {
        Self {
            proc0: DEFAULT_STACK.to_string(),
            proc1: DEFAULT_STACK.to_string(),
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
    pub kind: String,
    pub core: String,
    pub message: Option<String>,
    pub reply: Option<String>,
    #[serde(rename = "type")]
    pub block_type: Option<String>,
    pub direction: Option<String>,
    pub depth: Option<Directional<u32>>,
    pub notify: Option<Directional<String>>,
    pub overflow: Option<String>,
    pub placement: Option<String>,
    pub writer: Option<String>,
    pub linux_map: Option<String>,
}
/// A setting shared by both directions, or set separately for each ring.
#[derive(Clone, Debug, Deserialize, Serialize)]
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
        match self.kind.as_str() {
            "channel" => Some(Pair::Channel),
            "rpc" => Some(Pair::Rpc),
            _ => None,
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
            (Some(dn.clone()), Some(up.clone()))
        });
        let ring = |suffix, direction: &str, message: &String, depth, notify: Option<String>| {
            Cow::Owned(Shm {
                name: format!("{}-{suffix}", self.name),
                kind: "ring".into(),
                direction: Some(direction.into()),
                message: Some(message.clone()),
                reply: None,
                depth: Some(Directional::Shared(depth)),
                notify: notify.map(Directional::Shared),
                ..self.clone()
            })
        };
        Ok(vec![
            ring("dn", "linux-to-rp1", message, *dn, dn_notify),
            ring("up", "rp1-to-linux", reply, *up, up_notify),
        ])
    }

    fn uses_credit(&self, rpc: bool) -> bool {
        rp1_proto::shm::wake::uses_credit(
            self.notify() == Some("irq"),
            self.overflow.as_deref() == Some("overwrite"),
            rpc,
        )
    }

    fn depth(&self) -> Option<u32> {
        self.depth.as_ref().and_then(Directional::shared).copied()
    }

    fn notify(&self) -> Option<&str> {
        self.notify
            .as_ref()
            .and_then(Directional::shared)
            .map(String::as_str)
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
pub const SRAM_ALLOC_START: usize = rp1_proto::status::END;
pub const fn align(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

/// HAL type of a canonical peripheral name (`UART1`, `I2C1`, `ADC`, `TIMER.ALARM0`), from the
/// board instance table. Non-canonical spellings such as `TIMER.ALARM00` or `UART+1` would
/// name the same block twice and are rejected (review 3 #5).
pub fn peripheral_type(p: &str) -> Result<String> {
    if let Some(n) = p
        .strip_prefix("TIMER.ALARM")
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|n| *n < 4 && p == format!("TIMER.ALARM{n}"))
    {
        return Ok(format!("::rp1_hal::timer::Alarm<{n}>"));
    }
    let name = p.to_ascii_lowercase();
    match crate::board::find_instance(&name).filter(|_| p == name.to_ascii_uppercase()) {
        Some(i) => Ok(match i.kind {
            Kind::Uart => format!("::rp1_hal::uart::Token<{}>", i.number),
            Kind::I2c => format!("::rp1_hal::i2c::Token<{}>", i.number),
            Kind::Spi => format!("::rp1_hal::spi::Token<{}>", i.number),
            Kind::Adc => "::rp1_hal::adc::Token".into(),
            Kind::Pwm => format!("::rp1_hal::pwm::Token<{}>", i.number),
            Kind::Dma => "::rp1_hal::dma::Token".into(),
            Kind::Pio => "PioParts".into(),
        }),
        None => Err(crate::board::undeclarable(&name)
            .filter(|_| p == name.to_ascii_uppercase())
            .unwrap_or_else(|| format!("unknown or unsupported peripheral '{p}'"))
            .into()),
    }
}
pub fn peripheral_id(p: &str) -> Result<(u8, u16)> {
    peripheral_type(p)?;
    Ok(if let Some(n) = p.strip_prefix("UART") {
        (ownership_kind::BLOCK, n.parse()?)
    } else if let Some(n) = p.strip_prefix("I2C") {
        (ownership_kind::BLOCK, 32 + n.parse::<u16>()?)
    } else if let Some(n) = p.strip_prefix("SPI") {
        (
            ownership_kind::BLOCK,
            rp1_proto::BlockId::Spi0 as u16 + n.parse::<u16>()?,
        )
    } else if let Some(n) = p.strip_prefix("PWM") {
        (
            ownership_kind::BLOCK,
            rp1_proto::BlockId::Pwm0 as u16 + n.parse::<u16>()?,
        )
    } else if p == "ADC" {
        (ownership_kind::BLOCK, rp1_proto::BlockId::Adc as u16)
    } else if p == "DMA" {
        (ownership_kind::BLOCK, rp1_proto::BlockId::Dma as u16)
    } else if p == "PIO" {
        (ownership_kind::BLOCK, rp1_proto::BlockId::Pio as u16)
    } else {
        (
            ownership_kind::TIMER_ALARM,
            p.strip_prefix("TIMER.ALARM").unwrap().parse()?,
        )
    })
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
        let s = if core == 0 {
            &self.stack.proc0
        } else {
            &self.stack.proc1
        };
        let user = if let Some(s) = s.strip_suffix("KiB") {
            s.parse::<usize>()?
                .checked_mul(1024)
                .ok_or("stack overflow")?
        } else {
            s.parse()?
        };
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
        match self.services.scmi.as_ref().and_then(|s| s.core.as_deref()) {
            Some("proc1") => 1,
            _ => 0,
        }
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
        if let Some(core) = scmi.core.as_deref()
            && !matches!(core, "proc0" | "proc1")
        {
            return Err(format!(
                "E0: services.scmi.core must be \"proc0\" or \"proc1\", not {core:?}"
            )
            .into());
        }
        if let Some(priority) = scmi.priority
            && !matches!(priority, 6 | 7)
        {
            return Err(format!(
                "E0: services.scmi.priority must be 6 (the default) or 7, not {priority}: 2-5 are the control, device and doorbell priorities that preempt SCMI"
            )
            .into());
        }
        if self.clock.authority != "rp1" {
            return Err(
                "E5: services.scmi needs clock.authority = \"rp1\": the SCMI server answers for the clocks RP1 holds"
                    .into(),
            );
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
        if self.board != "rpi-cm5" || self.schema != 3 {
            return Err("unsupported schema or board".into());
        }
        if self.link_page != "16KiB" {
            return Err("v0.1 requires link_page = 16KiB".into());
        }
        if !matches!(self.clock.authority.as_str(), "rp1" | "linux") {
            return Err("invalid clock authority".into());
        }
        self.validate_services()?;
        if self.owned_instances().any(|i| i.kind == Kind::Pio) {
            if self.clock.authority != "rp1" {
                return Err("E4: PIO requires clock.authority = rp1".into());
            }
            if self.linux.gpiomem != crate::board::Gpiomem::Disable {
                return Err("E4: PIO requires linux.gpiomem = disable".into());
            }
        }
        // The rpi-cm5 board DTB routes RP1 clocks through SCMI (clk-rp1 disabled); the overlay
        // cannot hand them back to Linux, so nothing would answer its SCMI requests (review #7).
        if self.clock.authority == "linux" {
            return Err(
                "clock.authority = linux is unsupported on the v0.1 rpi-cm5 board; use rp1".into(),
            );
        }
        if self.clock.authority == "linux" && self.clock.clk_sys_hz.is_some() {
            return Err("clk_sys_hz requires clock.authority = rp1".into());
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
        if self.has_link_wake() && !(self.proc0.host_irq || self.proc1.host_irq) {
            return Err("IRQ link requires host_irq = true on its vector owner".into());
        }
        if self.startup_doorbell.is_some() {
            if !matches!(self.link_wake, LinkWakeProfile::Irq) || self.proc0.wait_timer.is_none() {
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
            if !matches!(r.core.as_str(), "proc0" | "proc1") {
                return Err("invalid shm core".into());
            }
            if r.linux_map.as_deref().is_some_and(|m| m != "uncached") {
                return Err("cached mmap is not supported in v0.1".into());
            }
            let regions = self.expand_regions(r)?;
            region_count += regions.len();
            if region_count > 64 {
                return Err("v0.1 supports at most 64 shm regions".into());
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
                if r.kind == "ring" && r.notify.is_none() {
                    r.to_mut().notify = Some(Directional::Shared("irq".into()));
                }
            }
        }
        Ok(regions)
    }

    fn validate_region(&self, r: &Shm, rpc: bool) -> Result<()> {
        match r.kind.as_str() {
            "ring" => {
                if r.message.is_none()
                    || r.block_type.is_some()
                    || r.writer.is_some()
                    || !matches!(
                        r.direction.as_deref(),
                        Some("rp1-to-linux" | "linux-to-rp1")
                    )
                {
                    return Err("ring requires message and direction; no type or writer".into());
                }
                if !r
                    .depth()
                    .is_some_and(|d| d.is_power_of_two() && d <= (1 << 30))
                {
                    return Err("ring depth must be a power of two <= 2^30".into());
                }
                if r.overflow
                    .as_deref()
                    .is_some_and(|s| !matches!(s, "reject" | "overwrite"))
                {
                    return Err("invalid overflow".into());
                }
                if r.placement.as_deref().is_some_and(|s| s != "reader-local") {
                    return Err("placement=linux is unimplemented".into());
                }
                match r.notify() {
                    None | Some("poll") => {}
                    // RP1 -> Linux: the producing core raises `rp1:irq`, so it must own the
                    // host interrupt. Linux -> RP1: Linux raises the owning core's doorbell.
                    Some("irq") => {
                        let owner = if r.core == "proc0" {
                            &self.proc0
                        } else {
                            &self.proc1
                        };
                        let credit = self.credit_wake() && r.uses_credit(rpc);
                        if credit && (!owner.host_irq || owner.doorbell.is_none()) {
                            return Err(format!(
                                "notify=irq on reject ring {} requires {}.host_irq and {}.doorbell for credit",
                                r.name, r.core, r.core
                            ).into());
                        }
                        if r.direction.as_deref() == Some("rp1-to-linux") && !owner.host_irq {
                            return Err(format!(
                                "notify=irq on ring {} requires {}.host_irq = true \
                                     (the producing core raises rp1:irq)",
                                r.name, r.core
                            )
                            .into());
                        }
                        if r.direction.as_deref() == Some("linux-to-rp1")
                            && owner.doorbell.is_none()
                        {
                            return Err(format!(
                                "notify=irq on ring {} requires {}.doorbell \
                                     (Linux raises the reading core's doorbell)",
                                r.name, r.core
                            )
                            .into());
                        }
                    }
                    Some(_) => return Err("invalid notify (poll or irq)".into()),
                }
            }
            "block" => {
                if r.block_type.is_none()
                    || r.message.is_some()
                    || r.direction.is_some()
                    || r.depth.is_some()
                    || r.notify.is_some()
                    || r.overflow.is_some()
                    || r.placement.is_some()
                    || !matches!(r.writer.as_deref(), Some("rp1" | "linux" | "both"))
                {
                    return Err(
                        "block requires type and writer; ring-only fields are forbidden".into(),
                    );
                }
            }
            _ => return Err("shm kind must be ring, block, channel or rpc".into()),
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
        let sram_start = if self.has_link_wake() {
            rp1_proto::wake::mailbox::END
        } else {
            SRAM_ALLOC_START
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
                let ty=*self.types.get(name).ok_or_else(||format!("type {name} missing: use configure_with_types and register TypeInfo::of::<T>() in build.rs"))?;
                if ty.size == 0
                    || ty.size > rp1_proto::SHM_MAX as usize - 8
                    || (r.kind == "ring" && ty.size > 65535)
                {
                    return Err("invalid message size (ring <= 65535, block < 16 MiB)".into());
                }
                let slot = 8usize
                    .checked_add(align(ty.size, 8))
                    .ok_or("slot overflow")?;
                let (ddr_len, sram_len) = if r.kind == "block" {
                    (slot, 0)
                } else {
                    let body = (r.depth().unwrap() as usize)
                        .checked_mul(slot)
                        .and_then(|n| n.checked_add(128))
                        .ok_or("ring size overflow")?;
                    if r.direction.as_deref() == Some("rp1-to-linux") {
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
                if sram
                    .checked_add(sram_len)
                    .is_none_or(|end| end > rp1_proto::LINK_LEN)
                {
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
                    sram_offset: u16::try_from(sram)?,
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
                .last()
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
            && self.spec.notify() == Some("irq")
            && (self.spec.direction.as_deref() == Some("linux-to-rp1")
                || (credit && self.spec.uses_credit(self.rpc)))
    }

    pub(crate) fn wire(&self) -> Result<ShmRegion<'_>> {
        let spec = &self.spec;
        let kind = match (spec.direction.as_deref(), spec.writer.as_deref()) {
            (Some("rp1-to-linux"), _) => ShmKind::RingToLinux,
            (Some("linux-to-rp1"), _) => ShmKind::RingToRp1,
            (_, Some("rp1")) => ShmKind::Block {
                writer: Writer::Rp1,
            },
            (_, Some("linux")) => ShmKind::Block {
                writer: Writer::Linux,
            },
            (_, Some("both")) => ShmKind::Block {
                writer: Writer::Both,
            },
            _ => return Err("invalid SHM direction or writer".into()),
        };
        Ok(ShmRegion {
            kind,
            core: self.core(),
            notify_irq: spec.notify() == Some("irq"),
            overwrite: spec.overflow.as_deref() == Some("overwrite"),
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
        if self.spec.core == "proc0" { 1 } else { 2 }
    }
}
