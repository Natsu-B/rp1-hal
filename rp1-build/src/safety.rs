//! `[package.metadata.rp1.safety]`: the safety outputs (design §5). Optional; without it the
//! image has none of their code.
//!
//! ```toml
//! [package.metadata.rp1.safety]
//! monitor = "proc0"       # its SysTick runs the monitor; the other core's runs the backstop
//! owner = "proc1"         # creates `Safe` and drives
//! progress_ms = 20        # P: each progress source beats at least this often
//! progress = ["loop"]     # the context of `Safe::service` ("loop" or "isr"), and "thread"
//! enable = { gpio = 6, kind = "gpio", safe = "low" }
//! outputs = [{ gpio = 12, kind = "pwm", safe = "low", drive = "8mA" }]
//! lease_ms = 100          # optional: Linux arms, and must feed the arm at least this often
//! ```
//!
//! With `lease_ms` the monitor core owns no `shm` endpoint: if the link goes down during one of
//! its accesses that core may hang, and it must not be the one that expires the lease.
//!
//! Each pin's pad (`drive`, `slew`, `pull`) is part of the declaration: FORCE stores it, and
//! nothing else writes the pad. Defaults: a `gpio` pin 4 mA, slow, pull-down (the HAL's
//! `PadConfig::OUTPUT_DEFAULT`), a `pwm` pin 8 mA, fast, no pull (the PWM driver's); input
//! enabled and Schmitt trigger on both.
//!
//! Refusals carry E7. The FORCE / RUN table is generated from the declaration, so the gate's
//! words are constants, and the declared pins belong to the generated `rp1::safety` only.
use crate::{
    Result,
    declaration::{Core, Instance},
    metadata::{CoreId, Declaration, keyword},
};
use rp1_pinmux::{PwmSignal, Signal};
use rp1_proto::note::{LeaseRecord, SafetyRecord};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Safety {
    pub monitor: CoreId,
    pub owner: CoreId,
    pub progress_ms: u32,
    /// The progress sources: the context of `Safe::service` ("loop" or "isr"), optionally
    /// "thread" (`ThreadBeat`). Default `["loop"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Vec<String>>,
    /// The longest time an arm may stay prepared but not released. Default 3 × progress_ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<u32>,
    /// L, the longest age of Linux's last feed. Without it the owner arms by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ms: Option<u32>,
    pub enable: SafetyPin,
    #[serde(default)]
    pub outputs: Vec<SafetyPin>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SafetyPin {
    pub gpio: u8,
    pub kind: PinKind,
    pub safe: SafeLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<Drive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slew: Option<Slew>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull: Option<Pull>,
}

keyword! {
    /// What drives a safety pin when released: RIO or PWM. `"pio"` is read and then refused
    /// (PIO outputs come with the PIO dead-man).
    pub enum PinKind {
        Gpio = "gpio",
        Pwm = "pwm",
        Pio = "pio",
    }
}
keyword! {
    /// The level FORCE drives.
    pub enum SafeLevel {
        Low = "low",
        High = "high",
    }
}
keyword! {
    /// A safety pin's pad drive strength.
    pub enum Drive {
        Ma2 = "2mA",
        Ma4 = "4mA",
        Ma8 = "8mA",
        Ma12 = "12mA",
    }
}
keyword! {
    /// A safety pin's pad slew rate.
    pub enum Slew {
        Slow = "slow",
        Fast = "fast",
    }
}
keyword! {
    /// A safety pin's pad pull.
    pub enum Pull {
        Off = "none",
        Down = "down",
        Up = "up",
        Keep = "keep",
    }
}

/// The SysTick counts at most 2^24 cycles of the 200 MHz clk_sys: S ≤ 83,886 µs.
const MAX_PROGRESS_MS: u32 = 335;
/// S = P/4 must be at least 1 ms.
const MIN_PROGRESS_MS: u32 = 4;
/// The shortest P with a lease ([`LeaseRecord::MIN_PERIOD_US`]).
const MIN_LEASED_PROGRESS_MS: u32 = LeaseRecord::MIN_PERIOD_US / 250;
const MAX_LEASE_MS: u32 = LeaseRecord::MAX_LEASE_MS;
/// M of design §10 that the preparation time assumes (rp1-hal `MONITOR_DELAY_BUDGET_US`).
const MONITOR_DELAY_BUDGET_US: u32 = rp1_proto::wire::MONITOR_DELAY_US;
/// rp1-hal implements `safety::Outputs` for tuples of up to four (the design's tuple limit);
/// every output also adds to each monitor tick's pin audit and to every FORCE.
const MAX_OUTPUTS: usize = 4;
const FUNCSEL_RIO: u8 = 5;
/// PADS_BANK0 bits: IE, DRIVE[5:4], PUE, PDE, SCHMITT, SLEWFAST.
const PAD_IE: u8 = 1 << 6;
const PAD_SCHMITT: u8 = 1 << 1;

/// One generated table row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TablePin {
    pub gpio: u8,
    pub funcsel: u8,
    pub safe_high: bool,
    pub pad: u8,
    /// PWM block and channel of a `pwm` row.
    pub pwm: Option<(u8, u8)>,
}

impl Safety {
    pub(crate) fn monitor_core(&self) -> usize {
        self.monitor.index()
    }
    pub(crate) fn owner_core(&self) -> usize {
        self.owner.index()
    }
    /// S, the period of the monitor and the backstop: P / 4.
    pub(crate) fn period_us(&self) -> u32 {
        self.progress_ms * 250
    }
    pub(crate) fn prepare_ms(&self) -> u32 {
        self.prepare_ms.unwrap_or(3 * self.progress_ms)
    }
    /// The NOTE's record of this declaration.
    pub(crate) fn record(&self) -> SafetyRecord {
        SafetyRecord {
            outputs: true,
            lease: self.lease_ms.map(|lease_ms| LeaseRecord {
                monitor: self.monitor_core() as u8,
                lease_ms,
                period_us: self.period_us(),
            }),
        }
    }
    /// Whether "thread" is a progress source.
    fn thread_progress(&self) -> Result<bool> {
        let sources = self.progress.clone().unwrap_or_else(|| vec!["loop".into()]);
        let service = sources
            .iter()
            .filter(|s| *s == "loop" || *s == "isr")
            .count();
        let thread = sources.iter().filter(|s| *s == "thread").count();
        if service != 1 || thread > 1 || service + thread != sources.len() {
            return Err(
                "E7: safety.progress must name the context of Safe::service once (\"loop\" or \"isr\"), and may add \"thread\""
                    .into(),
            );
        }
        Ok(thread == 1)
    }
    /// The pins declared, EN first.
    pub(crate) fn pins(&self) -> impl Iterator<Item = &SafetyPin> {
        std::iter::once(&self.enable).chain(&self.outputs)
    }

    /// The rules of the declaration and the table rows, EN first.
    pub(crate) fn table(&self, d: &Declaration) -> Result<Vec<TablePin>> {
        let owner = self.owner_core();
        if !(MIN_PROGRESS_MS..=MAX_PROGRESS_MS).contains(&self.progress_ms) {
            return Err(format!(
                "E7: safety.progress_ms must be {MIN_PROGRESS_MS}..={MAX_PROGRESS_MS} (the monitor period is progress_ms / 4 on the 24-bit SysTick)"
            )
            .into());
        }
        self.thread_progress()?;
        self.check_prepare()?;
        self.check_lease(d)?;
        if self.outputs.len() > MAX_OUTPUTS {
            return Err(format!(
                "E7: safety.outputs: {} outputs; at most {MAX_OUTPUTS} besides EN (one `Safe` takes one output or a tuple of up to {MAX_OUTPUTS})",
                self.outputs.len()
            )
            .into());
        }
        if self.enable.kind != PinKind::Gpio {
            return Err(
                "E7: safety.enable must be kind = \"gpio\": the gate drives EN through RIO".into(),
            );
        }
        for (index, core) in [&d.proc0, &d.proc1].into_iter().enumerate() {
            if core.systick {
                return Err(format!(
                    "E7: proc{index}.systick: the safety monitor and backstop use both cores' SysTick"
                )
                .into());
            }
        }
        // Only proc0's IRQ57 server has been checked with the gate (host tests, the static check,
        // the ISRAM fit, the lab boots of docs/safety.md); proc1's server and relay have not.
        if d.scmi_core() != 0 {
            return Err(
                "E7: [safety] with services.scmi core = \"proc1\" is not supported in this version; leave the SCMI server on proc0"
                    .into(),
            );
        }
        let core = if owner == 0 { &d.proc0 } else { &d.proc1 };
        let mut rows = Vec::new();
        for (index, pin) in self.pins().enumerate() {
            let name = if index == 0 {
                "safety.enable".to_string()
            } else {
                format!("safety.outputs[{}]", index - 1)
            };
            if rows.iter().any(|row: &TablePin| row.gpio == pin.gpio) {
                return Err(format!("E7: {name}: GPIO {} is listed twice", pin.gpio).into());
            }
            rows.push(self.row(d, core, pin, &name)?);
        }
        Ok(rows)
    }

    /// The owner prepares within 2P + settle + S + M (see `rp1_hal::safety`); the settle of a
    /// PWM output depends on its period, which `p.safety` checks when it starts the output.
    fn check_prepare(&self) -> Result<()> {
        let prepare = u64::from(self.prepare_ms()) * 1000;
        let fixed = 2 * u64::from(self.progress_ms) * 1000
            + u64::from(self.period_us())
            + u64::from(MONITOR_DELAY_BUDGET_US);
        if prepare > u64::from(u32::MAX) || fixed > prepare {
            return Err(format!(
                "E7: safety.prepare_ms must hold 2 × progress_ms + progress_ms / 4 + 1 ms (the monitor's delay) and the outputs' settle: at least {} ms",
                fixed.div_ceil(1000)
            )
            .into());
        }
        Ok(())
    }

    fn check_lease(&self, d: &Declaration) -> Result<()> {
        let Some(lease_ms) = self.lease_ms else {
            return Ok(());
        };
        let refuse = |why: String| Err(format!("E7: safety.lease_ms: {why}").into());
        if self.progress_ms < MIN_LEASED_PROGRESS_MS {
            return refuse(format!(
                "progress_ms must be at least {MIN_LEASED_PROGRESS_MS} with a lease"
            ));
        }
        if !(self.progress_ms..=MAX_LEASE_MS).contains(&lease_ms) {
            return refuse(format!(
                "{lease_ms} must be progress_ms ({}) ..= {MAX_LEASE_MS}",
                self.progress_ms
            ));
        }
        if self.monitor == self.owner {
            return refuse("the monitor must not be the owner core".into());
        }
        if let Some(shm) = d.shm.iter().find(|shm| shm.core == self.monitor) {
            return refuse(format!(
                "shm `{}` is on the monitor core {}, which may hang if the link goes down during an access; give it to {}",
                shm.name, self.monitor, self.owner
            ));
        }
        if d.shm.is_empty() {
            return refuse(
                "Linux feeds the lease within a session; declare at least one shm".into(),
            );
        }
        Ok(())
    }

    fn row(&self, d: &Declaration, core: &Core, pin: &SafetyPin, name: &str) -> Result<TablePin> {
        let safe_high = pin.safe == SafeLevel::High;
        let gpio = pin.gpio;
        if [&d.proc0, &d.proc1]
            .iter()
            .any(|c| c.gpio_irq.contains(&gpio))
        {
            return Err(format!(
                "E7: {name}: GPIO {gpio} is a gpio_irq pin; the gate's whole-word CTRL stores clear its interrupt masks"
            )
            .into());
        }
        let not_owned = || -> Result<TablePin> {
            Err(format!(
                "E7: {name}: GPIO {gpio} ({}) is not owned by the owner {}",
                pin.kind, self.owner
            )
            .into())
        };
        let (funcsel, pwm) = match pin.kind {
            PinKind::Gpio if core.gpio.contains(&gpio) => (FUNCSEL_RIO, None),
            PinKind::Pwm => match pwm_route(core, gpio) {
                Some((funcsel, block, channel)) => {
                    self.check_single_route(d, gpio, block, channel, name)?;
                    (funcsel, Some((block, channel)))
                }
                None => return not_owned(),
            },
            PinKind::Gpio => return not_owned(),
            PinKind::Pio => {
                return Err(format!(
                    "E7: {name}: kind = \"pio\" is not supported yet; PIO outputs come with the PIO dead-man (S2)"
                )
                .into());
            }
        };
        Ok(TablePin {
            gpio,
            funcsel,
            safe_high,
            pad: pad(pin),
            pwm,
        })
    }

    /// A declared PWM channel drives the declared pin only: no other pin of either core can
    /// carry its signal (the channel could be routed there before `p.safety` takes it, and the
    /// gate does not force that pin).
    fn check_single_route(
        &self,
        d: &Declaration,
        gpio: u8,
        block: u8,
        channel: u8,
        name: &str,
    ) -> Result<()> {
        let signal = Signal::Pwm(block, pwm_signal(channel));
        for core in [&d.proc0, &d.proc1] {
            if let Some(other) = core
                .pins()
                .into_iter()
                .find(|&p| p != gpio && rp1_pinmux::funcsel(p, signal).is_some())
            {
                return Err(format!(
                    "E7: {name}: GPIO {other} can also carry PWM{block} channel {channel}, which the gate cannot force; do not claim GPIO {other}"
                )
                .into());
            }
        }
        Ok(())
    }

    /// Warnings for build.rs.
    pub(crate) fn warnings(&self) -> Vec<&'static str> {
        if self.monitor == self.owner {
            vec![
                "safety: monitor and owner on the same core: a stop of that core is caught only by the backstop's stall report, and the one-core-stop rows of the guarantee table do not apply",
            ]
        } else {
            Vec::new()
        }
    }
}

/// The PADS_BANK0 word of a declared pin (FORCE stores it with OD = 0).
fn pad(pin: &SafetyPin) -> u8 {
    let pwm = pin.kind == PinKind::Pwm;
    let drive = match pin
        .drive
        .unwrap_or(if pwm { Drive::Ma8 } else { Drive::Ma4 })
    {
        Drive::Ma2 => 0,
        Drive::Ma4 => 1,
        Drive::Ma8 => 2,
        Drive::Ma12 => 3,
    };
    let slew = match pin
        .slew
        .unwrap_or(if pwm { Slew::Fast } else { Slew::Slow })
    {
        Slew::Slow => 0,
        Slew::Fast => 1,
    };
    let pull = match pin.pull.unwrap_or(if pwm { Pull::Off } else { Pull::Down }) {
        Pull::Off => 0,
        Pull::Down => 1,
        Pull::Up => 2,
        Pull::Keep => 3,
    };
    PAD_IE | drive << 4 | pull << 2 | PAD_SCHMITT | slew
}

fn pwm_signal(channel: u8) -> PwmSignal {
    [
        PwmSignal::Channel0,
        PwmSignal::Channel1,
        PwmSignal::Channel2,
        PwmSignal::Channel3,
    ][usize::from(channel & 3)]
}

/// The FUNCSEL, block and channel of the owner's PWM channel routed to `gpio`.
fn pwm_route(core: &Core, gpio: u8) -> Option<(u8, u8, u8)> {
    core.instances
        .iter()
        .find_map(|(name, instance)| match instance {
            Instance::Pwm(_) => instance
                .pin_signals(name)
                .into_iter()
                .find(|&(pin, signal)| pin == gpio && matches!(signal, Signal::Pwm(..)))
                .and_then(|(pin, signal)| {
                    let Signal::Pwm(block, channel) = signal else {
                        return None;
                    };
                    Some((rp1_pinmux::funcsel(pin, signal)?, block, channel as u8))
                }),
            _ => None,
        })
}

/// The generated `rp1::safety` module, and each core's resource field and its initializer.
pub(crate) struct Generated {
    pub module: String,
    /// `(field, initializer)` per core.
    pub fields: [(String, String); 2],
    /// The declared pins, which the owner's `ProcNPins` leaves out.
    pub pins: Vec<u8>,
}

pub(crate) fn generate(safety: &Safety, d: &Declaration) -> Result<Generated> {
    let rows = safety.table(d)?;
    let monitor = safety.monitor_core();
    let owner = safety.owner_core();
    let thread = safety.thread_progress()?;
    let backstop = 1 - monitor;
    let lease_us = safety.lease_ms.map_or(0, |ms| ms * 1000);
    let arming = safety
        .lease_ms
        .map_or("", |_| ", ::rp1_hal::safety::Leased");
    let row = |p: &TablePin| {
        format!(
            "::rp1_hal::safety::SafePin {{ gpio: {}, funcsel: {}, safe_high: {}, pad: {:#04x} }}",
            p.gpio, p.funcsel, p.safe_high, p.pad
        )
    };
    let outputs: Vec<String> = rows[1..].iter().map(row).collect();
    let mut m = String::from(
        "/// The safety outputs of `[package.metadata.rp1.safety]` (`rp1_hal::safety`).\npub mod safety {\n\
         ::rp1_rt::__safety_declared!();\n",
    );
    // The rows and the table are named resident statics (design C-1): the monitor reads them.
    writeln!(
        m,
        "/// The outputs' rows, in declaration order.\n#[::rp1_rt::resident(shared)]\n\
         static OUTPUTS: ::rp1_hal::safety::Rows<{}> = ::rp1_hal::safety::Rows([{}]);\n\
         /// The FORCE / RUN table and times.\n#[::rp1_rt::resident(shared)]\n\
         pub(crate) static TABLE: ::rp1_hal::safety::Table = unsafe {{ ::rp1_hal::safety::Table::__new(\n\
         ::rp1_hal::safety::Pins {{ enable: {}, outputs: &OUTPUTS.0 }},\n\
         {}, {}, {}, {owner}, {thread}) }};",
        outputs.len(),
        outputs.join(", "),
        row(&rows[0]),
        safety.period_us(),
        safety.progress_ms * 1000,
        safety.prepare_ms() * 1000,
    )?;
    writeln!(
        m,
        "#[unsafe(export_name = \"__rp1_p{monitor}_SysTick\")]\n#[::rp1_rt::resident(isram)]\n\
         unsafe extern \"C\" fn monitor() {{ unsafe {{ ::rp1_hal::safety::__monitor_tick::<{lease_us}>(&TABLE) }} }}\n\
         #[unsafe(export_name = \"__rp1_p{backstop}_SysTick\")]\n#[::rp1_rt::resident(isram)]\n\
         unsafe extern \"C\" fn backstop() {{ unsafe {{ ::rp1_hal::safety::__backstop_tick(&TABLE) }} }}\n\
         /// Every terminal state of a core forces the outputs (`rp1_rt::status`).\n\
         #[unsafe(no_mangle)]\n#[::rp1_rt::resident]\n\
         fn __rp1_safety_end(core: u32, state: u32) {{ unsafe {{ ::rp1_hal::safety::__end(&TABLE, core, state) }} }}"
    )?;
    owner_api(&mut m, &rows, thread, arming)?;
    m.push_str("}\n");
    let start = |core: usize| {
        if core == monitor {
            "unsafe { ::rp1_hal::safety::__start_monitor(&safety::TABLE) };".to_string()
        } else {
            format!("unsafe {{ ::rp1_hal::safety::__start_backstop(&safety::TABLE, {core}) }};")
        }
    };
    let fields = [0, 1].map(|core| {
        let (ty, value) = if core == owner {
            (
                "safety::Safety".to_string(),
                "safety::Safety::__new()".to_string(),
            )
        } else {
            (
                "::rp1_hal::safety::Reporter".to_string(),
                format!("::rp1_hal::safety::Reporter::__new(&safety::TABLE, {core})"),
            )
        };
        (
            format!("/// The safety outputs (`rp1::safety`).\npub safety: {ty},\n"),
            format!("safety: {{ {} unsafe {{ {value} }} }},\n", start(core)),
        )
    });
    Ok(Generated {
        module: m,
        fields,
        pins: rows.iter().map(|row| row.gpio).collect(),
    })
}

/// `Safety`, the owner's `p.safety`: one method per declared output in declaration order,
/// each on the stage the previous one returns, the last returning the `Safe`. The first
/// forces every declared pin. With no output, `enable()` returns the `Safe` of EN alone.
/// `arming` is the `Safe`'s second parameter, if it is not the default.
fn owner_api(m: &mut String, rows: &[TablePin], thread: bool, arming: &str) -> Result<()> {
    let outputs = &rows[1..];
    let ty = |row: &TablePin, generic: &str| match row.pwm {
        Some((block, channel)) => {
            format!("::rp1_hal::safety::PwmOutput<{block}, {channel}, {generic}>")
        }
        None => format!(
            "::rp1_hal::safety::GpioOutput<{}, {}>",
            row.gpio, row.safe_high
        ),
    };
    // The generic of output k (a PWM channel's interrupt capability), if it has one.
    let generic = |k: usize| outputs[k].pwm.map(|_| format!("I{k}"));
    let generics = |upto: usize| -> Vec<String> { (0..upto).filter_map(generic).collect() };
    let angle = |list: &[String]| {
        if list.is_empty() {
            String::new()
        } else {
            format!("<{}>", list.join(", "))
        }
    };
    let tuple = |upto: usize| -> String {
        let types: Vec<String> = (0..upto)
            .map(|k| ty(&outputs[k], generic(k).as_deref().unwrap_or("()")))
            .collect();
        match types.len() {
            1 => types[0].clone(),
            _ => format!("({})", types.join(", ")),
        }
    };
    let thread_field = if thread {
        "/// The thread's progress beat (`progress = [.., \"thread\"]`).\npub thread: ::rp1_hal::safety::ThreadBeat,\n"
    } else {
        ""
    };
    let thread_init = if thread {
        "thread: unsafe { ::rp1_hal::safety::ThreadBeat::__new() }, "
    } else {
        ""
    };
    writeln!(
        m,
        "/// The declared pins and the owner's right to create the one `Safe` (`rp1_hal::safety`).\n\
         pub struct Safety {{\n{thread_field}token: ::rp1_hal::safety::Token,\n}}\n\
         impl Safety {{\n/// # Safety\n/// Resources only, once, on the owner core.\n\
         pub(crate) unsafe fn __new() -> Self {{ Self {{ {thread_init}token: unsafe {{ ::rp1_hal::safety::Token::__new(&TABLE) }} }} }}\n}}"
    )?;
    if outputs.is_empty() {
        writeln!(
            m,
            "impl Safety {{\n/// FORCE and check EN, then its `Safe`.\n\
             pub fn enable(self) -> ::core::result::Result<::rp1_hal::safety::Safe<(){arming}>, ::rp1_hal::safety::SetupError> {{\n\
             let setup = unsafe {{ self.token.__force() }}?;\nOk(unsafe {{ setup.__finish(()) }})\n}}\n}}"
        )?;
        return Ok(());
    }
    for (k, row) in outputs.iter().enumerate() {
        let stage = if k == 0 {
            "Safety".to_string()
        } else {
            format!("Gpio{}Stage", row.gpio)
        };
        let earlier = generics(k);
        let own = generic(k);
        let mut method_generics = Vec::new();
        method_generics.extend(own.clone());
        let last = k + 1 == outputs.len();
        let next_generics = generics(k + 1);
        let output = if last {
            format!("::rp1_hal::safety::Safe<{}{arming}>", tuple(k + 1))
        } else {
            format!("Gpio{}Stage{}", outputs[k + 1].gpio, angle(&next_generics))
        };
        if k > 0 {
            writeln!(
                m,
                "/// The outputs before GPIO {gpio} have started; GPIO {gpio} is next.\n\
                 pub struct {stage}{g} {{ setup: ::rp1_hal::safety::Setup, started: ({}), }}",
                (0..k)
                    .map(|j| ty(&outputs[j], generic(j).as_deref().unwrap_or("()")) + ",")
                    .collect::<String>(),
                gpio = row.gpio,
                g = angle(&earlier),
            )?;
        }
        let (params, start, doc) = match row.pwm {
            Some((block, channel)) => (
                format!(
                    "channel: ::rp1_hal::pwm::Channel<{block}, {channel}, ::rp1_hal::pwm::Disabled, {}>, config: ::rp1_hal::pwm::Config",
                    own.as_deref().unwrap_or("()")
                ),
                "unsafe { setup.__pwm(channel, config) }?".to_string(),
                format!(
                    "GPIO {}: PWM{block} channel {channel} with `config`, from IDLE (duty 0).",
                    row.gpio
                ),
            ),
            None => (
                String::new(),
                "unsafe { setup.__gpio() }?".to_string(),
                format!(
                    "GPIO {}: a RIO output, from IDLE (its safe level, {}).",
                    row.gpio,
                    if row.safe_high { "high" } else { "low" }
                ),
            ),
        };
        let force_doc = if k == 0 {
            " First FORCE every declared pin and check it."
        } else {
            ""
        };
        let setup = if k == 0 {
            "let setup = unsafe { self.token.__force() }?;"
        } else {
            "let setup = self.setup;"
        };
        let started: Vec<String> = (0..k).map(|j| format!("self.started.{j}, ")).collect();
        let result = if last {
            format!(
                "Ok(unsafe {{ setup.__finish({}) }})",
                if k == 0 {
                    "out".to_string()
                } else {
                    format!("({}out)", started.concat())
                }
            )
        } else {
            format!(
                "Ok(Gpio{}Stage {{ setup, started: ({}out,) }})",
                outputs[k + 1].gpio,
                started.concat()
            )
        };
        writeln!(
            m,
            "impl{eg} {stage}{eg} {{\n/// {doc}{force_doc}\n\
             pub fn gpio{gpio}{mg}(self, {params}) -> ::core::result::Result<{output}, ::rp1_hal::safety::SetupError> {{\n\
             {setup}\nlet out = {start};\n{result}\n}}\n}}",
            eg = angle(&earlier),
            gpio = row.gpio,
            mg = angle(&method_generics),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "[proc1]\ngpio = [6, 7]\npwm0 = { channel0 = 12 }\n";
    const SAFETY: &str = "[safety]\nmonitor = 'proc0'\nowner = 'proc1'\nprogress_ms = 20\n\
        enable = { gpio = 6, kind = 'gpio', safe = 'low' }\n\
        outputs = [{ gpio = 12, kind = 'pwm', safe = 'low' }, { gpio = 7, kind = 'gpio', safe = 'high', drive = '12mA', pull = 'none' }]\n";

    const SCMI_PROC1: &str =
        "[services]\nscmi = { core = 'proc1' }\n[proc0]\nwait_timer = 'ALARM1'\n";

    #[test]
    fn the_scmi_server_on_proc0_by_name_is_accepted() {
        // Either core may monitor or own; the refusal is about proc1 serving SCMI only.
        for safety in [
            SAFETY.to_string(),
            SAFETY
                .replace("monitor = 'proc0'", "monitor = 'proc1'")
                .replace("owner = 'proc1'", "owner = 'proc0'"),
        ] {
            let cores = format!(
                "[services]\nscmi = {{ core = 'proc0', priority = 7 }}\n{}",
                if safety.contains("owner = 'proc0'") {
                    OWNER.replace("[proc1]", "[proc0]")
                } else {
                    OWNER.to_string()
                }
            );
            let d = declaration(&cores, &safety).unwrap();
            d.safety.as_ref().unwrap().table(&d).unwrap();
        }
    }

    fn declaration(cores: &str, safety: &str) -> std::result::Result<Declaration, String> {
        let d: Declaration =
            toml::from_str(&format!("{cores}{safety}")).map_err(|e| e.to_string())?;
        d.validate().map_err(|e| e.to_string())?;
        Ok(d)
    }

    /// The NOTE says whether the declaration has safety outputs.
    #[test]
    fn the_note_records_the_safety_outputs() {
        let safety = |d: &Declaration| {
            let desc = crate::wire::descriptor("t", "0.1.0", d, [0; 32], [0; 20]).unwrap();
            let note = rp1_proto::note::Note::parse(&desc).unwrap();
            rp1_proto::note::SafetyRecord::parse(note.get(rp1_proto::note::SAFETY).unwrap())
                .unwrap()
                .outputs
        };
        assert!(safety(&declaration(OWNER, SAFETY).unwrap()));
        assert!(!safety(&declaration(OWNER, "").unwrap()));
    }

    #[test]
    fn the_table_follows_the_declared_pins_enable_first() {
        let d = declaration(OWNER, SAFETY).unwrap();
        let table = d.safety.as_ref().unwrap().table(&d).unwrap();
        let pin = |gpio, funcsel, safe_high, pad, pwm| TablePin {
            gpio,
            funcsel,
            safe_high,
            pad,
            pwm,
        };
        assert_eq!(
            table,
            [
                // The gpio default: 4 mA, pull-down, Schmitt, slow, IE (PadConfig::OUTPUT_DEFAULT).
                pin(6, FUNCSEL_RIO, false, 0x56, None),
                // PWM0 channel 0 is FUNCSEL 0 on GPIO 12; the pwm default 8 mA, fast, no pull.
                pin(12, 0, false, 0x63, Some((0, 0))),
                // Declared: 12 mA, no pull.
                pin(7, FUNCSEL_RIO, true, 0x72, None),
            ]
        );
    }

    #[test]
    fn declarations_that_break_a_rule_are_refused() {
        let with = |from: &str, to: &str| SAFETY.replace(from, to);
        for (cores, safety, error) in [
            (
                OWNER,
                with("'proc1'\nprogress", "'proc2'\nprogress"),
                "unknown variant `proc2`, expected `proc0` or `proc1`",
            ),
            (
                OWNER,
                with("progress_ms = 20", "progress_ms = 3"),
                "E7: safety.progress_ms must be 4..=335",
            ),
            (
                OWNER,
                with("progress_ms = 20", "progress_ms = 336"),
                "E7: safety.progress_ms",
            ),
            // 2 × 20 + 5 + 1 = 46 ms.
            (
                OWNER,
                with("progress_ms = 20", "progress_ms = 20\nprepare_ms = 45"),
                "E7: safety.prepare_ms must hold 2 × progress_ms + progress_ms / 4 + 1 ms (the monitor's delay) and the outputs' settle: at least 46 ms",
            ),
            (
                OWNER,
                with(
                    "progress_ms = 20",
                    "progress_ms = 20\nprogress = ['thread']",
                ),
                "E7: safety.progress must name the context",
            ),
            (
                OWNER,
                with(
                    "progress_ms = 20",
                    "progress_ms = 20\nprogress = ['loop', 'isr']",
                ),
                "E7: safety.progress must name the context",
            ),
            (
                OWNER,
                with("gpio = 6, kind = 'gpio'", "gpio = 6, kind = 'pwm'"),
                "E7: safety.enable must be kind = \"gpio\"",
            ),
            (
                OWNER,
                with("safe = 'high'", "safe = 'on'"),
                "unknown variant `on`, expected `low` or `high`",
            ),
            (
                OWNER,
                with("monitor = 'proc0'", "monitor = 'core0'"),
                "unknown variant `core0`, expected `proc0` or `proc1`",
            ),
            (
                OWNER,
                with("safe = 'high'", "safe = { high = {} }"),
                "expected a string",
            ),
            (
                OWNER,
                with("kind = 'pwm'", "kind = 'dac'"),
                "unknown variant `dac`, expected one of `gpio`, `pwm`, `pio`",
            ),
            (
                OWNER,
                with("drive = '12mA'", "drive = '16mA'"),
                "unknown variant `16mA`, expected one of `2mA`, `4mA`, `8mA`, `12mA`",
            ),
            (
                OWNER,
                with("pull = 'none'", "pull = 'weak'"),
                "unknown variant `weak`, expected one of `none`, `down`, `up`, `keep`",
            ),
            (
                OWNER,
                with("pull = 'none'", "slew = 'medium'"),
                "unknown variant `medium`, expected `slow` or `fast`",
            ),
            // PIO outputs wait for the PIO dead-man (S2).
            (
                &format!("{OWNER}pio = {{ sms = [0], pins = [20] }}\n"),
                with("gpio = 7, kind = 'gpio'", "gpio = 20, kind = 'pio'"),
                "E7: safety.outputs[1]: kind = \"pio\" is not supported yet; PIO outputs come with the PIO dead-man (S2)",
            ),
            // Not the owner's: another core's pin, an undeclared pin, a pin of another driver.
            (
                &OWNER
                    .replace("[6, 7]", "[6]")
                    .replace("[proc1]", "[proc0]\ngpio = [7]\n[proc1]"),
                SAFETY.to_string(),
                "E7: safety.outputs[1]: GPIO 7 (gpio) is not owned by the owner proc1",
            ),
            (
                OWNER,
                with("gpio = 7, kind = 'gpio'", "gpio = 8, kind = 'gpio'"),
                "E7: safety.outputs[1]: GPIO 8",
            ),
            (
                OWNER,
                with("gpio = 12, kind = 'pwm'", "gpio = 7, kind = 'pwm'"),
                "E7: safety.outputs[0]: GPIO 7 (pwm)",
            ),
            (
                OWNER,
                with("gpio = 7, kind = 'gpio'", "gpio = 6, kind = 'gpio'"),
                "E7: safety.outputs[1]: GPIO 6 is listed twice",
            ),
            (
                &OWNER.replace("gpio = [6, 7]", "gpio = [6, 7]\ngpio_irq = [7]"),
                SAFETY.to_string(),
                "E7: safety.outputs[1]: GPIO 7 is a gpio_irq pin",
            ),
            (
                &format!("{OWNER}systick = true\n"),
                SAFETY.to_string(),
                "E7: proc1.systick",
            ),
            (
                &format!("[proc0]\nsystick = true\n{OWNER}"),
                SAFETY.to_string(),
                "E7: proc0.systick",
            ),
            (OWNER, with("outputs", "output"), "unknown field `output`"),
            (
                &format!(
                    "{SCMI_PROC1}{}",
                    OWNER.replace("[proc1]\n", "[proc1]\nwait_timer = 'ALARM2'\n")
                ),
                SAFETY.to_string(),
                "E7: [safety] with services.scmi core = \"proc1\" is not supported in this version",
            ),
        ] {
            let error_text = declaration(cores, &safety).expect_err(&safety);
            assert!(error_text.contains(error), "{safety}: {error_text}");
        }
    }

    /// Another pin that can carry the declared PWM channel would let the channel drive a pin
    /// the gate does not force. PWM0 channel 2 routes to GPIO 14 and 18.
    #[test]
    fn a_pwm_channel_that_another_claimed_pin_can_carry_is_refused() {
        let signal = Signal::Pwm(0, PwmSignal::Channel2);
        assert_eq!(
            rp1_pinmux::candidate_pins(signal).collect::<Vec<_>>(),
            [14, 18]
        );
        let owner = OWNER.replace("channel0 = 12", "channel2 = 14");
        let safety = SAFETY.replace("gpio = 12, kind = 'pwm'", "gpio = 14, kind = 'pwm'");
        declaration(&owner, &safety).unwrap();
        for cores in [
            owner.replace("[6, 7]", "[6, 7, 18]"),
            format!("[proc0]\ngpio = [18]\n{owner}"),
        ] {
            let error = declaration(&cores, &safety).unwrap_err();
            assert!(
                error.contains("E7: safety.outputs[0]: GPIO 18 can also carry PWM0 channel 2"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_monitor_and_backstop_own_both_systicks_and_the_owner_gets_the_pins() {
        let d = declaration(OWNER, SAFETY).unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        for expected in [
            "::rp1_rt::__safety_declared!();",
            "#[::rp1_rt::resident(shared)]\nstatic OUTPUTS: ::rp1_hal::safety::Rows<2> = ::rp1_hal::safety::Rows([::rp1_hal::safety::SafePin { gpio: 12, funcsel: 0, safe_high: false, pad: 0x63 }, ",
            "#[::rp1_rt::resident(shared)]\npub(crate) static TABLE: ::rp1_hal::safety::Table = unsafe { ::rp1_hal::safety::Table::__new(\n::rp1_hal::safety::Pins { enable: ::rp1_hal::safety::SafePin { gpio: 6, funcsel: 5, safe_high: false, pad: 0x56 }, outputs: &OUTPUTS.0 },\n5000, 20000, 60000, 1, false) };",
            "#[unsafe(export_name = \"__rp1_p0_SysTick\")]\n#[::rp1_rt::resident(isram)]\nunsafe extern \"C\" fn monitor() { unsafe { ::rp1_hal::safety::__monitor_tick::<0>(&TABLE) } }",
            "#[unsafe(export_name = \"__rp1_p1_SysTick\")]\n#[::rp1_rt::resident(isram)]\nunsafe extern \"C\" fn backstop() { unsafe { ::rp1_hal::safety::__backstop_tick(&TABLE) } }",
            "#[unsafe(no_mangle)]\n#[::rp1_rt::resident]\nfn __rp1_safety_end(",
            "pub fn gpio12<I0>(self, channel: ::rp1_hal::pwm::Channel<0, 0, ::rp1_hal::pwm::Disabled, I0>, config: ::rp1_hal::pwm::Config) -> ::core::result::Result<Gpio7Stage<I0>, ::rp1_hal::safety::SetupError>",
            "pub fn gpio7(self, ) -> ::core::result::Result<::rp1_hal::safety::Safe<(::rp1_hal::safety::PwmOutput<0, 0, I0>, ::rp1_hal::safety::GpioOutput<7, true>)>, ::rp1_hal::safety::SetupError>",
            "pub safety: safety::Safety,",
            "pub safety: ::rp1_hal::safety::Reporter,",
            "safety: { unsafe { ::rp1_hal::safety::__start_monitor(&safety::TABLE) }; unsafe { ::rp1_hal::safety::Reporter::__new(&safety::TABLE, 0) } },",
            "safety: { unsafe { ::rp1_hal::safety::__start_backstop(&safety::TABLE, 1) }; unsafe { safety::Safety::__new() } },",
        ] {
            assert!(source.contains(expected), "{expected}\n{source}");
        }
        // The declared pins are not in the owner's pins.
        let pins = &source[source.find("pub struct Proc1Pins {").unwrap()..];
        let pins = &pins[..pins.find('}').unwrap()];
        for gpio in [6, 7, 12] {
            assert!(!pins.contains(&format!("gpio{gpio}:")), "{pins}");
        }
        assert!(!source.contains("ThreadBeat"));
        assert!(d.warnings().iter().all(|w| !w.starts_with("safety")));
    }

    #[test]
    fn a_thread_progress_source_gives_the_owner_its_beat() {
        let d = declaration(
            OWNER,
            &SAFETY.replace(
                "progress_ms = 20",
                "progress_ms = 20\nprogress = ['isr', 'thread']",
            ),
        )
        .unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains("pub thread: ::rp1_hal::safety::ThreadBeat,"));
        assert!(source.contains("5000, 20000, 60000, 1, true) };"));
    }

    const RING: &str = "[[shm]]\nname = 'target'\nkind = 'ring'\ncore = 'proc1'\n\
        direction = 'linux-to-rp1'\nmessage = 'u32'\ndepth = 4\nnotify = 'poll'\n";
    const LEASED: &str = "progress_ms = 20\nlease_ms = 100";

    /// A declaration with a link, whose output owner is `owner`.
    fn leased(owner: &str, rings: &str, safety: &str) -> std::result::Result<Declaration, String> {
        let pins = OWNER.strip_prefix("[proc1]\n").unwrap();
        let (proc0, proc1) = if owner == "proc0" {
            (pins, "")
        } else {
            ("", pins)
        };
        let body = format!(
            "startup_doorbell = 26\n[proc0]\nwait_timer = 'ALARM0'\nhost_irq = true\n{proc0}\
             [proc1]\n{proc1}{rings}{safety}"
        );
        let mut d: Declaration = toml::from_str(&body).map_err(|e| e.to_string())?;
        d.types
            .insert("u32".into(), crate::metadata::TypeInfo::of::<u32>());
        d.validate().map_err(|e| e.to_string())?;
        Ok(d)
    }

    #[test]
    fn a_lease_is_generated_and_recorded() {
        for (monitor, owner, core) in [("proc0", "proc1", 0), ("proc1", "proc0", 1)] {
            let safety = SAFETY
                .replace("'proc0'", "monitor")
                .replace("'proc1'", "owner")
                .replace("= monitor", &format!("= '{monitor}'"))
                .replace("= owner", &format!("= '{owner}'"))
                .replace("progress_ms = 20", LEASED);
            let d = leased(owner, &RING.replace("proc1", owner), &safety).unwrap();
            let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
            for expected in [
                format!("__rp1_p{core}_SysTick"),
                "__monitor_tick::<100000>(&TABLE)".into(),
                "::rp1_hal::safety::GpioOutput<7, true>), ::rp1_hal::safety::Leased>, ".into(),
            ] {
                assert!(source.contains(&expected), "{expected}\n{source}");
            }
            let desc = crate::wire::descriptor("t", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
            let note = rp1_proto::note::Note::parse(&desc).unwrap();
            assert_eq!(
                note.get(rp1_proto::note::SAFETY).unwrap().value,
                [1, core, 0, 0, 100, 0, 0, 0, 0x88, 0x13, 0, 0]
            );
        }
        let alone = SAFETY
            .replace("outputs = [", "outputs = []\n#")
            .replace("progress_ms = 20", LEASED);
        let d = leased("proc1", RING, &alone).unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains("::rp1_hal::safety::Safe<(), ::rp1_hal::safety::Leased>"));
    }

    #[test]
    fn leases_that_break_a_rule_are_refused() {
        let with = |times: &str| SAFETY.replace("progress_ms = 20", times);
        for times in [
            "progress_ms = 7\nlease_ms = 7",
            "progress_ms = 20\nlease_ms = 20",
            "progress_ms = 335\nlease_ms = 10000",
        ] {
            leased("proc1", RING, &with(times)).unwrap();
        }
        let one_core = with(LEASED).replace("monitor = 'proc0'", "monitor = 'proc1'");
        let on_monitor = format!(
            "{RING}{}",
            RING.replace("proc1", "proc0").replace("target", "other")
        );
        for (rings, safety, error) in [
            (
                RING,
                with("progress_ms = 20\nlease_ms = 19"),
                "19 must be progress_ms (20) ..= 10000",
            ),
            (
                RING,
                with("progress_ms = 20\nlease_ms = 10001"),
                "10001 must be",
            ),
            (RING, with("progress_ms = 20\nlease_ms = 0"), "0 must be"),
            (
                RING,
                with("progress_ms = 6\nlease_ms = 100"),
                "progress_ms must be at least 7",
            ),
            (RING, one_core, "the monitor must not be the owner core"),
            (
                &on_monitor,
                with(LEASED),
                "shm `other` is on the monitor core proc0",
            ),
            (
                "",
                with(LEASED),
                "Linux feeds the lease within a session; declare at least one shm",
            ),
        ] {
            let got = leased("proc1", rings, &safety).unwrap_err();
            assert!(
                got.contains(&format!("E7: safety.lease_ms: {error}")),
                "{error}: {got}"
            );
        }
        // Without a lease the same declarations stay legal.
        leased("proc1", "", &with("progress_ms = 6")).unwrap();
        leased("proc1", &on_monitor, SAFETY).unwrap();
    }

    /// `rp1_hal::safety::Outputs` takes one output or a tuple of up to four.
    #[test]
    fn at_most_four_outputs_are_accepted_besides_enable() {
        let cores = "[proc1]\ngpio = [6, 7, 8, 9, 10, 11]\n";
        let safety = |count: u8| {
            let outputs: Vec<String> = (7..7 + count)
                .map(|gpio| format!("{{ gpio = {gpio}, kind = 'gpio', safe = 'low' }}"))
                .collect();
            SAFETY.replace(
                &SAFETY[SAFETY.find("outputs = [").unwrap()..],
                &format!("outputs = [{}]\n", outputs.join(", ")),
            )
        };
        let d = declaration(cores, &safety(4)).unwrap();
        assert_eq!(d.safety.as_ref().unwrap().table(&d).unwrap().len(), 5);
        let error = declaration(cores, &safety(5)).unwrap_err();
        assert!(
            error.contains("E7: safety.outputs: 5 outputs; at most 4 besides EN"),
            "{error}"
        );
    }

    #[test]
    fn enable_alone_gives_its_safe() {
        let d = declaration(OWNER, &SAFETY.replace("outputs = [", "outputs = []\n#")).unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains(
            "pub fn enable(self) -> ::core::result::Result<::rp1_hal::safety::Safe<()>, ::rp1_hal::safety::SetupError>"
        ));
    }

    #[test]
    fn monitor_and_owner_on_one_core_is_allowed_with_a_warning() {
        let d = declaration(
            OWNER,
            &SAFETY.replace("monitor = 'proc0'", "monitor = 'proc1'"),
        )
        .unwrap();
        assert!(
            d.warnings()
                .iter()
                .any(|w| w.starts_with("safety: monitor and owner on the same core"))
        );
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains(
            "__rp1_p1_SysTick\")]\n#[::rp1_rt::resident(isram)]\nunsafe extern \"C\" fn monitor()"
        ));
        assert!(source.contains("__start_backstop(&safety::TABLE, 0)"));
    }

    #[test]
    fn without_the_declaration_only_the_feature_check_is_generated() {
        let d = declaration(OWNER, "").unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert_eq!(source.matches("safety").count(), 1);
        assert!(source.contains("::rp1_rt::__safety_undeclared!();"));
        assert!(!toml::to_string(&d).unwrap().contains("safety"));
    }
}

/// The generated code of the declarations that rp1-hal's `safety` tests compile (their pins,
/// their chain, the unsafe entries). `RP1_BLESS=1` rewrites the files.
#[cfg(test)]
#[test]
fn rp1_hals_compile_fixtures_are_current() {
    const FIXTURE: &str = "[proc0]\nwait_timer = 'ALARM1'\n[proc1]\ngpio = [6, 7]\ntimer = ['ALARM0']\n\
        pwm0 = { channel0 = 12, channel1 = 13 }\n\
        [safety]\nmonitor = 'proc0'\nowner = 'proc1'\nprogress_ms = 20\nprogress = ['isr', 'thread']\n\
        enable = { gpio = 6, kind = 'gpio', safe = 'low' }\n\
        outputs = [{ gpio = 12, kind = 'pwm', safe = 'low' }, { gpio = 7, kind = 'gpio', safe = 'high' }]\n";
    // The most outputs a declaration may have.
    const FOUR: &str = "[proc1]\ngpio = [6, 7, 8]\npwm0 = { channel0 = 12, channel1 = 13 }\n\
        [safety]\nmonitor = 'proc0'\nowner = 'proc1'\nprogress_ms = 20\n\
        enable = { gpio = 6, kind = 'gpio', safe = 'low' }\n\
        outputs = [{ gpio = 12, kind = 'pwm', safe = 'low' }, { gpio = 13, kind = 'pwm', safe = 'low' }, \
        { gpio = 7, kind = 'gpio', safe = 'high' }, { gpio = 8, kind = 'gpio', safe = 'low' }]\n";
    for (file, fixture) in [
        ("safety_generated.inc", FIXTURE),
        ("safety_generated_four.inc", FOUR),
    ] {
        compile_fixture_is_current(file, fixture);
    }
}

#[cfg(test)]
fn compile_fixture_is_current(file: &str, fixture: &str) {
    let d: Declaration = toml::from_str(fixture).unwrap();
    d.validate().unwrap();
    let source = crate::resources(&d, &[], &d.shm_layout().unwrap())
        .unwrap()
        .replace(
            r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
            r#"b"""#,
        );
    let text = format!(
        "// Generated by rp1-build's `rp1_hals_compile_fixtures_are_current` from:\n{}\n{source}",
        fixture
            .lines()
            .map(|l| format!("// {l}\n"))
            .collect::<String>()
    );
    let path = std::path::Path::new("../rp1-hal/tests").join(file);
    if std::env::var_os("RP1_BLESS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap_or_default(),
        text,
        "{file}: rerun with RP1_BLESS=1"
    );
}
