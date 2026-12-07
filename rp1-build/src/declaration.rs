//! Schema 2 ownership model and its validation. Error codes:
//! E0 malformed declaration (unknown key, wrong value type), E1 pin claimed twice,
//! E2 pin cannot carry that signal, E3 instance declared twice, E4 not available on the board
//! (kept for Linux, unsupported), E5 missing signal or `gpio_irq` outside `gpio`,
//! E7 a `safety` rule (`crate::safety`).
use crate::{
    Result,
    board::{self, Kind},
    metadata::{Alarm, Declaration},
};
use rp1_pinmux::{I2cSignal, Signal, SpiSignal, UartSignal, candidate_pins, funcsel};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct UartPins {
    pub tx: Option<u8>,
    pub rx: Option<u8>,
    pub cts: Option<u8>,
    pub rts: Option<u8>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct I2cPins {
    pub sda: Option<u8>,
    pub scl: Option<u8>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SpiPins {
    pub sck: Option<u8>,
    pub mosi: Option<u8>,
    pub miso: Option<u8>,
}

/// Optional bank-0 outputs; ownership always covers all four channels of the block.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PwmPins {
    pub channel0: Option<u8>,
    pub channel1: Option<u8>,
    pub channel2: Option<u8>,
    pub channel3: Option<u8>,
}

/// The block is exclusive to one core, even when only one SM is selected.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PioSelection {
    pub sms: Vec<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DmaChannels {
    /// Defaults to IRQ delivery on a verified owner with a wait timer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub irq: Option<bool>,
    /// Omitted in legacy declarations, which grant all eight channels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<u8>>,
    /// Optional linker-reserved shared SRAM backing for the generated leases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<DmaPool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DmaPool {
    pub slots: u32,
    /// Capacity of each slot in bytes.
    pub bytes: u32,
}

impl DmaChannels {
    pub(crate) fn selected(&self) -> &[u8] {
        self.channels
            .as_deref()
            .unwrap_or(&[0, 1, 2, 3, 4, 5, 6, 7])
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Instance {
    Pwm(PwmPins),
    Uart(UartPins),
    I2c(I2cPins),
    Spi(SpiPins),
    Adc {},
    Dma(DmaChannels),
    Pio(PioSelection),
}

fn signal_name(signal: Signal) -> String {
    match signal {
        Signal::Uart(n, role) => format!(
            "UART{n}_{}",
            match role {
                UartSignal::Tx => "TX",
                UartSignal::Rx => "RX",
                UartSignal::Cts => "CTS",
                UartSignal::Rts => "RTS",
                UartSignal::IrRx => "IRRX",
                UartSignal::IrTx => "IRTX",
                UartSignal::Ri => "RI",
                UartSignal::Dtr => "DTR",
                UartSignal::Dcd => "DCD",
                UartSignal::Dsr => "DSR",
            }
        ),
        Signal::I2c(n, role) => format!(
            "I2C{n}_{}",
            match role {
                I2cSignal::Sda => "SDA",
                I2cSignal::Scl => "SCL",
            }
        ),
        Signal::Spi(n, role) => format!(
            "SPI{n}_{}",
            match role {
                SpiSignal::Sclk => "SCK",
                SpiSignal::Mosi => "MOSI",
                SpiSignal::Miso => "MISO",
                SpiSignal::Sio2 => "SIO2",
                SpiSignal::Sio3 => "SIO3",
                SpiSignal::Cs(_) => "CS",
            }
        ),
        Signal::Pwm(n, role) => format!("PWM{n}_{role:?}"),
        _ => unreachable!(),
    }
}

fn parse_pin_table<T: serde::de::DeserializeOwned>(value: toml::Value, path: &str) -> Result<T> {
    if !value.is_table() {
        return Err(format!("E0: {path} must be a pin table").into());
    }
    value
        .try_into()
        .map_err(|e| format!("E0: {path}: {e}").into())
}

impl Instance {
    pub(crate) fn parse(name: &str, value: toml::Value, owner: &str) -> Result<Self> {
        if let Some(why) = board::undeclarable(name) {
            return Err(why.into());
        }
        let Some(info) = board::find_instance(name) else {
            let known: Vec<_> = board::INSTANCES.iter().map(|i| i.name).collect();
            return Err(format!(
                "E0: unknown key '{name}' in {owner} (instances: {})",
                known.join(", ")
            )
            .into());
        };
        let path = format!("{owner}.{name}");
        Ok(match info.kind {
            Kind::Uart => {
                // Linux may keep its flow-control pins; RP1 has no flow-control driver, so a
                // declared CTS/RTS would be a pin nobody can mux.
                if owner != "linux.keep"
                    && let Some(key) = value
                        .as_table()
                        .and_then(|t| t.keys().find(|k| *k == "cts" || *k == "rts"))
                {
                    return Err(format!(
                        "E4: {path}.{key}: UART flow control is not supported yet (declare the pin in gpio)"
                    )
                    .into());
                }
                Self::Uart(parse_pin_table(value, &path)?)
            }
            Kind::I2c => Self::I2c(parse_pin_table(value, &path)?),
            Kind::Pwm => Self::Pwm(parse_pin_table(value, &path)?),
            Kind::Spi => {
                if let Some(key) = value
                    .as_table()
                    .and_then(|t| t.keys().find(|k| k.starts_with("cs")))
                {
                    return Err(format!("E4: {path}.{key}: hardware CS is unsupported").into());
                }
                Self::Spi(parse_pin_table(value, &path)?)
            }
            Kind::Adc => {
                if value.as_table().is_none_or(|t| !t.is_empty()) {
                    return Err(format!("E0: {path} must be an empty table").into());
                }
                Self::Adc {}
            }
            Kind::Pio => {
                if owner == "linux.keep" {
                    return Err("E4: Linux PIO is reserved by the stock profile".into());
                }
                let pio: PioSelection = parse_pin_table(value, &path)?;
                if pio.sms.is_empty() {
                    return Err(format!("E5: {path}.sms needs at least one state machine").into());
                }
                let mut selected = 0u8;
                for &sm in &pio.sms {
                    if sm >= 4 || selected & (1 << sm) != 0 {
                        return Err(format!(
                            "E0: {path}.sms: state machine {sm} is repeated or outside 0..3"
                        )
                        .into());
                    }
                    selected |= 1 << sm;
                }
                for &pin in &pio.pins {
                    validate_pin(pin)?;
                }
                Self::Pio(pio)
            }
            Kind::Dma => {
                let dma: DmaChannels = parse_pin_table(value, &path)?;
                if owner == "linux.keep" && (dma.channels.is_some() || dma.pool.is_some()) {
                    return Err(format!("E4: {path}: Linux owns the whole DMA controller").into());
                }
                let mut seen = 0u8;
                for &channel in dma.selected() {
                    if channel >= 8 || seen & (1 << channel) != 0 {
                        return Err(format!(
                            "E0: {path}.channels: channel {channel} is repeated or outside 0..7"
                        )
                        .into());
                    }
                    seen |= 1 << channel;
                }
                if let Some(DmaPool { slots, bytes }) = dma.pool
                    && (slots == 0
                        || bytes == 0
                        || bytes % 16 != 0
                        || u64::from(slots) * u64::from(bytes) > 48 * 1024)
                {
                    return Err(format!(
                        "E0: {path}.pool: use nonzero slots of a multiple of 16 bytes within 48 KiB"
                    )
                    .into());
                }
                Self::Dma(dma)
            }
        })
    }

    fn signals(&self, n: u8) -> Vec<(&'static str, Option<u8>, Signal)> {
        match self {
            Self::Uart(p) => vec![
                ("tx", p.tx, Signal::Uart(n, UartSignal::Tx)),
                ("rx", p.rx, Signal::Uart(n, UartSignal::Rx)),
                ("cts", p.cts, Signal::Uart(n, UartSignal::Cts)),
                ("rts", p.rts, Signal::Uart(n, UartSignal::Rts)),
            ],
            Self::I2c(p) => vec![
                ("sda", p.sda, Signal::I2c(n, I2cSignal::Sda)),
                ("scl", p.scl, Signal::I2c(n, I2cSignal::Scl)),
            ],
            Self::Spi(p) => vec![
                ("sck", p.sck, Signal::Spi(n, SpiSignal::Sclk)),
                ("mosi", p.mosi, Signal::Spi(n, SpiSignal::Mosi)),
                ("miso", p.miso, Signal::Spi(n, SpiSignal::Miso)),
            ],
            Self::Pwm(p) => vec![
                (
                    "channel0",
                    p.channel0,
                    Signal::Pwm(n, rp1_pinmux::PwmSignal::Channel0),
                ),
                (
                    "channel1",
                    p.channel1,
                    Signal::Pwm(n, rp1_pinmux::PwmSignal::Channel1),
                ),
                (
                    "channel2",
                    p.channel2,
                    Signal::Pwm(n, rp1_pinmux::PwmSignal::Channel2),
                ),
                (
                    "channel3",
                    p.channel3,
                    Signal::Pwm(n, rp1_pinmux::PwmSignal::Channel3),
                ),
            ],
            Self::Adc {} | Self::Dma(_) | Self::Pio(_) => vec![],
        }
    }
    fn required(&self) -> &'static [&'static str] {
        match self {
            Self::Uart(_) => &["tx", "rx"],
            Self::I2c(_) => &["sda", "scl"],
            Self::Spi(_) => &["sck", "mosi", "miso"],
            Self::Adc {} | Self::Dma(_) | Self::Pwm(_) | Self::Pio(_) => &[],
        }
    }
    fn number(name: &str) -> u8 {
        board::find_instance(name).map_or(0, |i| i.number)
    }

    /// Declared signal names and GPIOs for an instance key.
    pub fn pins(&self, name: &str) -> Vec<(&'static str, u8)> {
        if let Self::Pio(p) = self {
            return p.pins.iter().map(|&pin| ("pins", pin)).collect();
        }
        self.signals(Self::number(name))
            .into_iter()
            .filter_map(|(role, pin, _)| pin.map(|pin| (role, pin)))
            .collect()
    }
    /// The declared GPIOs of a pin-table instance with their signals (not PIO).
    pub(crate) fn pin_signals(&self, name: &str) -> Vec<(u8, Signal)> {
        self.signals(Self::number(name))
            .into_iter()
            .filter_map(|(_, pin, signal)| pin.map(|pin| (pin, signal)))
            .collect()
    }
    fn validate(&self, name: &str, owner: &str) -> Result<()> {
        // Check the key/variant too: callers may construct or mutate the public model in Rust.
        let parsed = Self::parse(name, toml::Value::try_from(self)?, owner)?;
        if std::mem::discriminant(self) != std::mem::discriminant(&parsed) {
            return Err(format!("E0: {owner}.{name}: wrong instance pin table").into());
        }
        let signals = self.signals(Self::number(name));
        if signals
            .iter()
            .any(|(role, pin, _)| self.required().contains(role) && pin.is_none())
        {
            return Err(format!("E5: {owner}.{name} needs {}", self.required().join(", ")).into());
        }
        for (role, pin, signal) in signals {
            let Some(pin) = pin else {
                continue;
            };
            validate_pin(pin)?;
            if funcsel(pin, signal).is_none() {
                let choices = candidate_pins(signal)
                    .map(|p| format!("GPIO{p}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let actual = rp1_pinmux::BANK0
                    .get(usize::from(pin))
                    .and_then(|row| {
                        row.iter().enumerate().find(|(_, s)| {
                            matches!((signal, s),
                        (Signal::Uart(n, _), Signal::Uart(m, _)) |
                        (Signal::I2c(n, _), Signal::I2c(m, _)) |
                        (Signal::Spi(n, _), Signal::Spi(m, _)) |
                        (Signal::Pwm(n, _), Signal::Pwm(m, _)) if n == *m)
                        })
                    })
                    .map(|(alt, s)| format!("{} (alt{alt})", signal_name(*s)))
                    .unwrap_or_else(|| "no signal for this block".into());
                return Err(format!("E2: {owner}.{name}.{role} = {pin}: GPIO{pin} is {actual}, not {}; {} is on {choices}", signal_name(signal), signal_name(signal)).into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Core {
    pub gpio: Vec<u8>,
    pub gpio_irq: Vec<u8>,
    pub timer: Vec<Alarm>,
    /// One dedicated deadline alarm, with its generated interrupt handler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_timer: Option<Alarm>,
    /// `periodic`: where this core's control period runs (design §4.6). `"wait_timer"` puts it
    /// on the core's wait alarm; `"ALARMn"` dedicates alarm n to an interrupt-driven period.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub periodic: Option<Periodic>,
    /// `systick = true`: the application handles this core's SysTick exception
    /// (`#[interrupt(procN)] fn SysTick()`) and receives `systick`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub systick: bool,
    /// `host_irq = true`: this core owns the RP1 -> Linux interrupt (`rp1_link::notify`)
    /// and the overlay adds the `rp1:irq` UIO node.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub host_irq: bool,
    /// `doorbell = N`: Linux interrupts this core by setting the `PROCn_INTF` force bit of
    /// bank-0 pin N (note LINK). Claims the pin; it is not also a `gpio`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doorbell: Option<u8>,
    /// Use the app's one IO_BANK0 dispatcher for this core's doorbell.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub custom_doorbell_handler: bool,
    /// Per-driver escape hatches, serialized as flattened `key = true` entries.
    #[serde(flatten)]
    pub custom_driver_handlers: BTreeMap<&'static str, bool>,
    /// `heartbeat = { period_ms = N }`: this core calls `rp1_rt::status::beat` at least every
    /// N ms, so Linux may judge it stalled (note LINK).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat: Option<Heartbeat>,
    #[serde(flatten)]
    pub instances: BTreeMap<String, Instance>,
}

/// The alarm of a core's control period. Read from a string only (`"wait_timer"` or an alarm
/// name) and written back as the same string.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(into = "String")]
pub enum Periodic {
    /// The period's deadline rides on the core's `wait_timer` alarm.
    WaitTimer,
    /// A dedicated alarm whose interrupt the application handles (`#[interrupt] fn TIMER_n`).
    Alarm(Alarm),
}

impl From<Periodic> for String {
    fn from(periodic: Periodic) -> Self {
        match periodic {
            Periodic::WaitTimer => "wait_timer".into(),
            Periodic::Alarm(alarm) => alarm.as_str().into(),
        }
    }
}

impl<'de> Deserialize<'de> for Periodic {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        const NAMES: &[&str] = &["wait_timer", "ALARM0", "ALARM1", "ALARM2", "ALARM3"];
        let name = String::deserialize(d)?;
        if name == "wait_timer" {
            return Ok(Self::WaitTimer);
        }
        Alarm::from_name(&name)
            .map(Self::Alarm)
            .ok_or_else(|| serde::de::Error::unknown_variant(&name, NAMES))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Heartbeat {
    pub period_ms: u16,
}

impl Core {
    pub(crate) fn parse(mut values: BTreeMap<String, toml::Value>, owner: &str) -> Result<Self> {
        let mut core = Self::default();
        fn field<T: serde::de::DeserializeOwned>(v: toml::Value, path: String) -> Result<T> {
            v.try_into().map_err(|e| format!("E0: {path}: {e}").into())
        }
        if let Some(v) = values.remove("gpio") {
            core.gpio = field(v, format!("{owner}.gpio"))?;
        }
        if let Some(v) = values.remove("gpio_irq") {
            core.gpio_irq = field(v, format!("{owner}.gpio_irq"))?;
        }
        if let Some(v) = values.remove("timer") {
            core.timer = field(v, format!("{owner}.timer"))?;
        }
        if let Some(v) = values.remove("wait_timer") {
            core.wait_timer = Some(field(v, format!("{owner}.wait_timer"))?);
        }
        if let Some(v) = values.remove("periodic") {
            core.periodic = Some(field(v, format!("{owner}.periodic"))?);
        }
        if let Some(v) = values.remove("systick") {
            core.systick = field(v, format!("{owner}.systick"))?;
        }
        if let Some(v) = values.remove("host_irq") {
            core.host_irq = field(v, format!("{owner}.host_irq"))?;
        }
        if let Some(v) = values.remove("doorbell") {
            core.doorbell = Some(field(v, format!("{owner}.doorbell"))?);
        }
        if let Some(v) = values.remove("custom_doorbell_handler") {
            core.custom_doorbell_handler = field(v, format!("{owner}.custom_doorbell_handler"))?;
        }
        for irq in crate::driver_irq::DRIVERS {
            if let Some(value) = values.remove(irq.custom)
                && field(value, format!("{owner}.{}", irq.custom))?
            {
                core.custom_driver_handlers.insert(irq.custom, true);
            }
        }
        if let Some(v) = values.remove("heartbeat") {
            let heartbeat: Heartbeat = field(v, format!("{owner}.heartbeat"))?;
            if heartbeat.period_ms == 0 {
                return Err(format!("E0: {owner}.heartbeat.period_ms must be at least 1").into());
            }
            core.heartbeat = Some(heartbeat);
        }
        for (name, value) in values {
            core.instances
                .insert(name.clone(), Instance::parse(&name, value, owner)?);
        }
        Ok(core)
    }
    /// All owned pins in ascending order.
    pub fn pins(&self) -> Vec<u8> {
        let mut pins = self.gpio.clone();
        pins.extend(self.doorbell);
        for (name, instance) in &self.instances {
            pins.extend(instance.pins(name).into_iter().map(|(_, p)| p));
        }
        pins.sort_unstable();
        pins
    }

    /// The dedicated alarm of `periodic = "ALARMn"`.
    pub fn periodic_alarm(&self) -> Option<Alarm> {
        match self.periodic {
            Some(Periodic::Alarm(alarm)) => Some(alarm),
            _ => None,
        }
    }

    /// Timer alarms (`timer` in declaration order, `periodic`, `wait_timer`), then instances in
    /// name order.
    pub fn peripherals(&self) -> Vec<String> {
        self.timer
            .iter()
            .copied()
            .chain(self.periodic_alarm())
            .chain(self.wait_timer)
            .map(|s| format!("TIMER.{s}"))
            .chain(self.instances.keys().map(|s| s.to_ascii_uppercase()))
            .collect()
    }
}

fn validate_pin(pin: u8) -> Result<()> {
    if let Some(line) = board::linux_line(pin) {
        return Err(
            format!("E4: GPIO {pin} is board line {line}, owned by Linux on rpi-cm5").into(),
        );
    }
    if pin >= 28 {
        return Err(format!("E2: GPIO {pin} is out of range (bank 0 is GPIO 0..27)").into());
    }
    Ok(())
}

impl Declaration {
    pub(crate) fn validate_ownership(&self) -> Result<()> {
        let mut blocks = BTreeMap::new();
        let mut pins = BTreeMap::new();
        if let Some(log) = &self.log {
            if log.sink != "uart0" || log.baudrate == 0 {
                return Err("E0: invalid UART0 log declaration".into());
            }
            blocks.insert("uart0".to_string(), "the log sink".to_string());
            pins.insert(14, "log.uart0.tx".to_string());
            pins.insert(15, "log.uart0.rx".to_string());
        }
        // Attribute the board default to the board and an explicit linux.keep to the user.
        let (keep, keeper, pin_prefix) = match &self.linux.keep {
            Some(keep) => (keep.clone(), "Linux by linux.keep", "linux.keep."),
            None => (
                board::linux_keep_default(),
                "Linux by board rpi-cm5 (default linux.keep)",
                BOARD_KEEP,
            ),
        };
        for (name, instance) in &keep {
            instance.validate(name, "linux.keep")?;
            if let Some(previous) = blocks.insert(name.clone(), keeper.into()) {
                return Err(format!(
                    "E3: {} is declared by both {previous} and linux.keep",
                    name.to_ascii_uppercase()
                )
                .into());
            }
            for (role, pin) in instance.pins(name) {
                claim_pin(&mut pins, pin, format!("{pin_prefix}{name}.{role}"))?;
            }
        }
        for (owner, core) in [("proc0", &self.proc0), ("proc1", &self.proc1)] {
            for name in core.instances.keys() {
                if let Some(previous) = blocks.insert(name.clone(), owner.into()) {
                    return Err(format!(
                        "E3: {} is declared by both {previous} and {owner}",
                        name.to_ascii_uppercase()
                    )
                    .into());
                }
            }
            match core.periodic {
                Some(Periodic::WaitTimer) if core.wait_timer.is_none() => {
                    return Err(format!(
                        "E5: {owner}.periodic = \"wait_timer\" needs {owner}.wait_timer"
                    )
                    .into());
                }
                Some(Periodic::Alarm(alarm)) if core.wait_timer == Some(alarm) => {
                    return Err(format!(
                        "E3: {owner}.periodic and {owner}.wait_timer both name TIMER.{alarm}; \
                         a period on the wait alarm is periodic = \"wait_timer\""
                    )
                    .into());
                }
                _ => {}
            }
            for alarm in core
                .timer
                .iter()
                .copied()
                .chain(core.wait_timer)
                .chain(core.periodic_alarm())
            {
                if let Some(previous) = blocks.insert(format!("timer.{alarm}"), owner.into()) {
                    return Err(format!(
                        "E3: TIMER.{alarm} is declared by both {previous} and {owner}"
                    )
                    .into());
                }
            }
        }
        if self.proc0.host_irq && self.proc1.host_irq {
            return Err(
                "E3: host_irq is declared by both proc0 and proc1 (one core owns the interrupt)"
                    .into(),
            );
        }
        // The host interrupt's MSI-X vector is TIMER alarm 3's: an unmasked alarm 3 would hold
        // the vector's source high and swallow the pulses (`rp1_proto::irq`).
        let host_alarm = crate::board::alarm_of_irq(rp1_proto::irq::VECTOR)
            .ok_or("the host interrupt vector is no TIMER alarm's line")?;
        for (owner, core) in [("proc0", &self.proc0), ("proc1", &self.proc1)] {
            let alarm = format!("timer.ALARM{host_alarm}");
            if core.host_irq
                && let Some(previous) = blocks.insert(alarm, format!("{owner}.host_irq"))
            {
                return Err(format!(
                    "E3: TIMER.ALARM{host_alarm} is declared by {previous} but {owner}.host_irq owns it \
                     (its interrupt is the host interrupt's MSI-X vector)"
                )
                .into());
            }
        }
        if let Some(pin) = self.startup_doorbell {
            validate_pin(pin)?;
            claim_pin(&mut pins, pin, "proc0.startup_doorbell".into())?;
        }
        for (index, (owner, core)) in [("proc0", &self.proc0), ("proc1", &self.proc1)]
            .into_iter()
            .enumerate()
        {
            for pin in &core.gpio {
                validate_pin(*pin)?;
                claim_pin(&mut pins, *pin, format!("{owner}.gpio"))?;
            }
            if core.custom_doorbell_handler && core.doorbell.is_none() {
                return Err(format!("E5: {owner}.custom_doorbell_handler needs doorbell").into());
            }
            let custom = crate::driver_irq::DRIVERS
                .iter()
                .filter(|irq| irq.is_custom(core));
            for irq in custom.clone() {
                if !core.instances.contains_key(irq.instance) {
                    return Err(format!("E5: {owner}.{} needs {}", irq.custom, irq.instance).into());
                }
                // PIO has two driver rows for one custom handler flag.
                let has_route = custom
                    .clone()
                    .filter(|other| other.custom == irq.custom)
                    .try_fold(false, |found, candidate| -> Result<bool> {
                        Ok(found | candidate.line(index)?.is_some())
                    })?;
                if !has_route {
                    return Err(format!("E5: {owner}.{} has no verified route", irq.custom).into());
                }
            }
            if let Some(pin) = core.doorbell {
                validate_pin(pin)?;
                claim_pin(&mut pins, pin, format!("{owner}.doorbell"))?;
            }
            // Each listed pin becomes one generated field, so a repeat must fail here like a
            // repeated `gpio` pin rather than as uncompilable generated code.
            let mut irq_pins = BTreeMap::new();
            for pin in &core.gpio_irq {
                if !core.gpio.contains(pin) {
                    return Err(format!("E5: gpio_irq {pin} is not in {owner}.gpio").into());
                }
                claim_pin(&mut irq_pins, *pin, format!("{owner}.gpio_irq"))?;
            }
            for (name, instance) in &core.instances {
                instance.validate(name, owner)?;
                for (role, pin) in instance.pins(name) {
                    claim_pin(&mut pins, pin, format!("{owner}.{name}.{role}"))?;
                }
            }
        }
        for path in &self.linux.dma_disable {
            if !blocks
                .get("dma")
                .is_some_and(|owner| owner == "proc0" || owner == "proc1")
                || path.strip_prefix('/').is_none_or(|rest| {
                    rest.split('/').any(|part| {
                        part.is_empty()
                            || !part
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b",._+@-".contains(&b))
                    })
                })
            {
                return Err(format!(
                    "E0: linux.dma_disable needs an RP1 DMA claim and absolute node paths: {path:?}"
                )
                .into());
            }
        }
        Ok(())
    }
}
/// Claim prefix of pins the board keeps for Linux by default.
const BOARD_KEEP: &str = "board:";
fn claim_pin(pins: &mut BTreeMap<u8, String>, pin: u8, owner: String) -> Result<()> {
    if let Some(previous) = pins.insert(pin, owner.clone()) {
        if let Some(signal) = previous.strip_prefix(BOARD_KEEP) {
            return Err(format!(
                "E4: GPIO {pin} is kept for Linux ({signal}) by board rpi-cm5; claimed by {owner}"
            )
            .into());
        }
        return Err(format!("E1: GPIO {pin} is claimed by both {previous} and {owner}").into());
    }
    Ok(())
}
