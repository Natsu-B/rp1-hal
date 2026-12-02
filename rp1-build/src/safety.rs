//! `[package.metadata.rp1.safety]`: the safety outputs (design §5). Optional; without it the
//! image has none of their code.
//!
//! ```toml
//! [package.metadata.rp1.safety]
//! monitor = "proc0"       # its SysTick runs the monitor; the other core's runs the backstop
//! owner = "proc1"         # creates `Safe` and drives
//! progress_ms = 20        # P: the owner calls `Safe::service` at least this often
//! enable = { gpio = 6, kind = "gpio", safe = "low" }
//! outputs = [{ gpio = 12, kind = "pwm", safe = "low" }]
//! ```
//!
//! Refusals carry E7. The FORCE / RUN table is generated from the declaration, so the gate's
//! words are constants.
use crate::{
    Result,
    declaration::{Core, Instance},
    metadata::Declaration,
};
use rp1_pinmux::Signal;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Safety {
    pub monitor: String,
    pub owner: String,
    pub progress_ms: u32,
    /// The longest time an arm may stay prepared but not released. Default 3 × progress_ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<u32>,
    pub enable: SafetyPin,
    #[serde(default)]
    pub outputs: Vec<SafetyPin>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SafetyPin {
    pub gpio: u8,
    /// What drives the pin when released: "gpio" (RIO), "pwm" or "pio".
    pub kind: String,
    /// The level FORCE drives: "low" or "high".
    pub safe: String,
}

/// The SysTick counts at most 2^24 cycles of the 200 MHz clk_sys: S ≤ 83,886 µs.
const MAX_PROGRESS_MS: u32 = 335;
/// S = P/4 must be at least 1 ms.
const MIN_PROGRESS_MS: u32 = 4;
/// FUNCSEL of RIO and of PIO.
const FUNCSEL_RIO: u8 = 5;
const FUNCSEL_PIO: u8 = 7;
/// The pads FORCE stores: the PWM driver's (IE, 8 mA, Schmitt, fast) and
/// `PadConfig::OUTPUT_DEFAULT` with IE (4 mA, pull-down, Schmitt) for RIO and PIO.
const PAD_PWM: u8 = 0x63;
const PAD_OUTPUT: u8 = 0x56;

/// One generated table row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TablePin {
    pub gpio: u8,
    pub funcsel: u8,
    pub safe_high: bool,
    pub pad: u8,
}

fn core_index(name: &str, key: &str) -> Result<usize> {
    match name {
        "proc0" => Ok(0),
        "proc1" => Ok(1),
        _ => Err(format!("E0: safety.{key} must be \"proc0\" or \"proc1\"").into()),
    }
}

impl Safety {
    pub(crate) fn monitor_core(&self) -> Result<usize> {
        core_index(&self.monitor, "monitor")
    }
    pub(crate) fn owner_core(&self) -> Result<usize> {
        core_index(&self.owner, "owner")
    }
    /// S, the period of the monitor and the backstop: P / 4.
    pub(crate) fn period_us(&self) -> u32 {
        self.progress_ms * 250
    }
    pub(crate) fn prepare_ms(&self) -> u32 {
        self.prepare_ms.unwrap_or(3 * self.progress_ms)
    }

    /// The rules of the declaration and the table rows, EN first.
    pub(crate) fn table(&self, d: &Declaration) -> Result<Vec<TablePin>> {
        let owner = self.owner_core()?;
        self.monitor_core()?;
        if !(MIN_PROGRESS_MS..=MAX_PROGRESS_MS).contains(&self.progress_ms) {
            return Err(format!(
                "E7: safety.progress_ms must be {MIN_PROGRESS_MS}..={MAX_PROGRESS_MS} (the monitor period is progress_ms / 4 on the 24-bit SysTick)"
            )
            .into());
        }
        let prepare = self.prepare_ms();
        if prepare < self.progress_ms || prepare > u32::MAX / 1000 {
            return Err(
                "E7: safety.prepare_ms must be at least progress_ms (4 monitor periods)".into(),
            );
        }
        if self.enable.kind != "gpio" {
            return Err(
                "E7: safety.enable must be kind = \"gpio\": Safe drives EN through RIO".into(),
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
        let core = if owner == 0 { &d.proc0 } else { &d.proc1 };
        let mut rows = Vec::new();
        for (index, pin) in std::iter::once(&self.enable)
            .chain(&self.outputs)
            .enumerate()
        {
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

    fn row(&self, d: &Declaration, core: &Core, pin: &SafetyPin, name: &str) -> Result<TablePin> {
        let safe_high = match pin.safe.as_str() {
            "low" => false,
            "high" => true,
            _ => return Err(format!("E0: {name}.safe must be \"low\" or \"high\"").into()),
        };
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
        let (funcsel, pad) = match pin.kind.as_str() {
            "gpio" if core.gpio.contains(&gpio) => (FUNCSEL_RIO, PAD_OUTPUT),
            "pio" if pio_pins(core).contains(&gpio) => (FUNCSEL_PIO, PAD_OUTPUT),
            "pwm" => match pwm_funcsel(core, gpio) {
                Some(funcsel) => (funcsel, PAD_PWM),
                None => return not_owned(),
            },
            "gpio" | "pio" => return not_owned(),
            _ => {
                return Err(format!("E0: {name}.kind must be \"gpio\", \"pwm\" or \"pio\"").into());
            }
        };
        Ok(TablePin {
            gpio,
            funcsel,
            safe_high,
            pad,
        })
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

fn pio_pins(core: &Core) -> Vec<u8> {
    core.instances
        .values()
        .filter_map(|instance| match instance {
            Instance::Pio(p) => Some(p.pins.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The FUNCSEL of the owner's PWM channel routed to `gpio`.
fn pwm_funcsel(core: &Core, gpio: u8) -> Option<u8> {
    core.instances
        .iter()
        .find_map(|(name, instance)| match instance {
            Instance::Pwm(_) => instance
                .pin_signals(name)
                .into_iter()
                .find(|&(pin, signal)| pin == gpio && matches!(signal, Signal::Pwm(..)))
                .and_then(|(pin, signal)| rp1_pinmux::funcsel(pin, signal)),
            _ => None,
        })
}

/// The generated `rp1::safety` module, and each core's resource field and its initializer.
pub(crate) struct Generated {
    pub module: String,
    /// `(field, initializer)` per core.
    pub fields: [(String, String); 2],
}

pub(crate) fn generate(safety: &Safety, d: &Declaration) -> Result<Generated> {
    let rows = safety.table(d)?;
    let monitor = safety.monitor_core()?;
    let owner = safety.owner_core()?;
    let backstop = 1 - monitor;
    let row = |p: &TablePin| {
        format!(
            "::rp1_hal::safety::SafePin {{ gpio: {}, funcsel: {}, safe_high: {}, pad: {:#04x} }}",
            p.gpio, p.funcsel, p.safe_high, p.pad
        )
    };
    let outputs: Vec<String> = rows[1..].iter().map(row).collect();
    let mut m = String::from(
        "/// The safety outputs of `[package.metadata.rp1.safety]` (`rp1_hal::safety`).\npub mod safety {\n\
         const _: () = ::rp1_rt::status::__REQUIRES_SAFETY;\n",
    );
    writeln!(
        m,
        "/// The FORCE / RUN table and times. Resident (design C-1).\n\
         #[cfg_attr(all(target_arch = \"arm\", target_os = \"none\"), unsafe(link_section = \".shared.rp1_resident.rp1_safety_table\"))]\n\
         pub static TABLE: ::rp1_hal::safety::Table = ::rp1_hal::safety::Table {{\n\
         pins: ::rp1_hal::safety::Pins {{ enable: {}, outputs: &[{}] }},\n\
         period_us: {}, progress_us: {}, prepare_us: {}, monitor: {monitor},\n}};",
        row(&rows[0]),
        outputs.join(", "),
        safety.period_us(),
        safety.progress_ms * 1000,
        safety.prepare_ms() * 1000,
    )?;
    writeln!(
        m,
        "#[unsafe(export_name = \"__rp1_p{monitor}_SysTick\")]\n#[::rp1_rt::resident(isram)]\n\
         unsafe extern \"C\" fn monitor() {{ unsafe {{ ::rp1_hal::safety::__monitor_tick(&TABLE) }} }}\n\
         #[unsafe(export_name = \"__rp1_p{backstop}_SysTick\")]\n#[::rp1_rt::resident(isram)]\n\
         unsafe extern \"C\" fn backstop() {{ unsafe {{ ::rp1_hal::safety::__backstop_tick(&TABLE) }} }}\n\
         /// Every terminal state of a core forces the outputs (`rp1_rt::status`).\n\
         #[unsafe(no_mangle)]\n#[::rp1_rt::resident]\n\
         fn __rp1_safety_end(core: u32, state: u32) {{ ::rp1_hal::safety::__end(&TABLE, core, state) }}\n}}"
    )?;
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
                format!("::rp1_hal::safety::Token<{}>", rows[0].gpio),
                format!("::rp1_hal::safety::Token::__new(&safety::TABLE, {core})"),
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
    Ok(Generated { module: m, fields })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str =
        "[proc1]\ngpio = [6, 7]\npwm0 = { channel0 = 12 }\npio = { sms = [0], pins = [20] }\n";
    const SAFETY: &str = "[safety]\nmonitor = 'proc0'\nowner = 'proc1'\nprogress_ms = 20\n\
        enable = { gpio = 6, kind = 'gpio', safe = 'low' }\n\
        outputs = [{ gpio = 12, kind = 'pwm', safe = 'low' }, { gpio = 7, kind = 'gpio', safe = 'high' }, { gpio = 20, kind = 'pio', safe = 'low' }]\n";

    fn declaration(cores: &str, safety: &str) -> std::result::Result<Declaration, String> {
        let d: Declaration =
            toml::from_str(&format!("{cores}{safety}")).map_err(|e| e.to_string())?;
        d.validate().map_err(|e| e.to_string())?;
        Ok(d)
    }

    #[test]
    fn the_table_follows_the_declared_pins_enable_first() {
        let d = declaration(OWNER, SAFETY).unwrap();
        let table = d.safety.as_ref().unwrap().table(&d).unwrap();
        let pin = |gpio, funcsel, safe_high, pad| TablePin {
            gpio,
            funcsel,
            safe_high,
            pad,
        };
        assert_eq!(
            table,
            [
                pin(6, FUNCSEL_RIO, false, PAD_OUTPUT),
                // PWM0 channel 0 is FUNCSEL 0 on GPIO 12.
                pin(12, 0, false, PAD_PWM),
                pin(7, FUNCSEL_RIO, true, PAD_OUTPUT),
                pin(20, FUNCSEL_PIO, false, PAD_OUTPUT),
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
                "E0: safety.owner",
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
            (
                OWNER,
                with("progress_ms = 20", "progress_ms = 20\nprepare_ms = 19"),
                "E7: safety.prepare_ms",
            ),
            (
                OWNER,
                with("gpio = 6, kind = 'gpio'", "gpio = 6, kind = 'pio'"),
                "E7: safety.enable must be kind = \"gpio\"",
            ),
            (
                OWNER,
                with("safe = 'high'", "safe = 'on'"),
                "E0: safety.outputs[1].safe",
            ),
            (
                OWNER,
                with("kind = 'pwm'", "kind = 'dac'"),
                "E0: safety.outputs[0].kind",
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
                with("gpio = 20, kind = 'pio'", "gpio = 6, kind = 'gpio'"),
                "E7: safety.outputs[2]: GPIO 6 is listed twice",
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
        ] {
            let error_text = declaration(cores, &safety).expect_err(&safety);
            assert!(error_text.contains(error), "{safety}: {error_text}");
        }
    }

    #[test]
    fn the_monitor_and_backstop_own_both_systicks_and_the_owner_gets_the_token() {
        let d = declaration(OWNER, SAFETY).unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        for expected in [
            "const _: () = ::rp1_rt::status::__REQUIRES_SAFETY;",
            "enable: ::rp1_hal::safety::SafePin { gpio: 6, funcsel: 5, safe_high: false, pad: 0x56 }",
            "outputs: &[::rp1_hal::safety::SafePin { gpio: 12, funcsel: 0, safe_high: false, pad: 0x63 }, ",
            "period_us: 5000, progress_us: 20000, prepare_us: 60000, monitor: 0,",
            "#[unsafe(export_name = \"__rp1_p0_SysTick\")]\n#[::rp1_rt::resident(isram)]\nunsafe extern \"C\" fn monitor() { unsafe { ::rp1_hal::safety::__monitor_tick(&TABLE) } }",
            "#[unsafe(export_name = \"__rp1_p1_SysTick\")]\n#[::rp1_rt::resident(isram)]\nunsafe extern \"C\" fn backstop() { unsafe { ::rp1_hal::safety::__backstop_tick(&TABLE) } }",
            "#[unsafe(no_mangle)]\n#[::rp1_rt::resident]\nfn __rp1_safety_end(",
            "pub safety: ::rp1_hal::safety::Token<6>,",
            "pub safety: ::rp1_hal::safety::Reporter,",
            "safety: { unsafe { ::rp1_hal::safety::__start_monitor(&safety::TABLE) }; unsafe { ::rp1_hal::safety::Reporter::__new(&safety::TABLE, 0) } },",
            "safety: { unsafe { ::rp1_hal::safety::__start_backstop(&safety::TABLE, 1) }; unsafe { ::rp1_hal::safety::Token::__new(&safety::TABLE, 1) } },",
        ] {
            assert!(source.contains(expected), "{expected}\n{source}");
        }
        assert!(d.warnings().iter().all(|w| !w.starts_with("safety")));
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
    fn without_the_declaration_nothing_is_generated_and_the_hash_is_unchanged() {
        let d = declaration(OWNER, "").unwrap();
        let source = crate::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(!source.contains("safety"));
        assert!(!toml::to_string(&d).unwrap().contains("safety"));
    }
}
