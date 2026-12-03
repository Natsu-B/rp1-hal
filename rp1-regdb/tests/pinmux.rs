use std::{fs, path::PathBuf, process::Command};

use rp1_pinmux::{I2cSignal, PwmSignal, Signal, SpiSignal, UartSignal, candidate_pins, funcsel};
use rp1_regdb::pinmux::{self, Bank0};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn bank() -> Bank0 {
    pinmux::load(&root().join("data/pinmux/bank0.toml")).unwrap()
}

#[test]
fn generation_is_current_and_check_rejects_stale_output() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("generated.rs");
    let hal = temp.path().join("pinmux.rs");
    pinmux::generate(&bank(), &output).unwrap();
    pinmux::generate_hal(&bank(), &hal).unwrap();
    assert_eq!(
        fs::read(&output).unwrap(),
        fs::read(root().join("../rp1-pinmux/src/generated.rs")).unwrap()
    );
    assert_eq!(
        fs::read(&hal).unwrap(),
        fs::read(root().join("../rp1-hal/src/pinmux.rs")).unwrap()
    );
    let check = || {
        Command::new(env!("CARGO_BIN_EXE_rp1-regdb"))
            .args(["generate-pinmux", "--check"])
            .arg(root().join("data/pinmux/bank0.toml"))
            .args([&output, &hal])
            .output()
            .unwrap()
    };
    assert!(check().status.success());
    for stale in [&output, &hal] {
        let current = fs::read(stale).unwrap();
        fs::write(stale, "// stale\n").unwrap();
        assert!(!check().status.success());
        fs::write(stale, current).unwrap();
    }
}

#[test]
fn rejects_incomplete_unordered_unknown_duplicate_and_mismatched_rows() {
    let mut invalid = bank();
    invalid.pins.pop();
    assert!(invalid.validate().is_err());
    let mut invalid = bank();
    invalid.pins.swap(0, 1);
    assert!(invalid.validate().is_err());
    let mut invalid = bank();
    invalid.pins[0].functions[0] = "SPI0_UNKNOWN".into();
    assert!(invalid.validate().is_err());
    let mut invalid = bank();
    invalid.pins[0].functions[0] = invalid.pins[0].functions[1].clone();
    assert!(invalid.validate().is_err());
    let mut invalid = bank();
    invalid.pins[0].functions[6] = "PROC_RIO[1]".into();
    assert!(invalid.validate().is_err());
    // Array length and unknown TOML fields are rejected by deserialization.
    assert!(toml::from_str::<Bank0>("[[pins]]\ngpio=0\nfunctions=['-']").is_err());
    assert!(toml::from_str::<Bank0>("pins=[]\nextra=1").is_err());
}

fn numbers(text: &str) -> Vec<u8> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap())
        .collect()
}

/// rp1-hal's generated routes are exactly the UART0..4 TX/RX, I2C0..3 and SPI master
/// SCLK/MOSI/MISO and PWM0 channel cells of the table, and include the hardware-tested ones.
#[test]
fn hal_routes_agree_with_the_table_in_both_directions() {
    let hal = fs::read_to_string(root().join("../rp1-hal/src/pinmux.rs")).unwrap();
    let mut routes = Vec::new();
    for line in hal.lines().filter(|line| line.starts_with("impl ")) {
        let (route, rest) = line["impl ".len()..].split_once('<').unwrap();
        let nums = numbers(rest);
        let (n, pin) = (nums[0], *nums.last().unwrap());
        let signal = match route {
            "pwm::PinRoute" => Signal::Pwm(
                n,
                [
                    PwmSignal::Channel0,
                    PwmSignal::Channel1,
                    PwmSignal::Channel2,
                    PwmSignal::Channel3,
                ][nums[1] as usize],
            ),
            "uart::TxPin" => Signal::Uart(n, UartSignal::Tx),
            "uart::RxPin" => Signal::Uart(n, UartSignal::Rx),
            "i2c::Sda" => Signal::I2c(n, I2cSignal::Sda),
            "i2c::Scl" => Signal::I2c(n, I2cSignal::Scl),
            "spi::Sck" => Signal::Spi(n, SpiSignal::Sclk),
            "spi::Mosi" => Signal::Spi(n, SpiSignal::Mosi),
            "spi::Miso" => Signal::Spi(n, SpiSignal::Miso),
            _ => panic!("{line}"),
        };
        routes.push((pin, signal));
    }
    // FUNC is on the line after the impl.
    let funcs: Vec<u8> = hal
        .lines()
        .filter_map(|line| line.trim().strip_prefix("const FUNC: u8 = "))
        .map(|f| f.trim_end_matches(';').parse().unwrap())
        .collect();
    assert_eq!(funcs.len(), routes.len());
    for (&(pin, signal), &func) in routes.iter().zip(&funcs) {
        assert_eq!(funcsel(pin, signal), Some(func), "GPIO{pin} {signal:?}");
    }
    let mut signals = Vec::new();
    for n in 0..5 {
        signals.extend([UartSignal::Tx, UartSignal::Rx].map(|r| Signal::Uart(n, r)));
    }
    for n in 0..4 {
        signals.extend([I2cSignal::Sda, I2cSignal::Scl].map(|r| Signal::I2c(n, r)));
    }
    for n in [0, 1, 2, 3, 5] {
        signals
            .extend([SpiSignal::Sclk, SpiSignal::Mosi, SpiSignal::Miso].map(|r| Signal::Spi(n, r)));
    }
    signals.extend(
        [
            PwmSignal::Channel0,
            PwmSignal::Channel1,
            PwmSignal::Channel2,
            PwmSignal::Channel3,
        ]
        .map(|r| Signal::Pwm(0, r)),
    );
    let expected: usize = signals.iter().map(|&s| candidate_pins(s).count()).sum();
    assert_eq!(routes.len(), expected);
    assert_eq!(expected, 10 + 18 + 15 + 6);
    for &signal in &signals {
        for pin in candidate_pins(signal) {
            assert!(routes.contains(&(pin, signal)), "GPIO{pin} {signal:?}");
        }
    }
    // HW: the UART0 log, I2C1 and SPI0 routes of the lab firmware.
    for (pin, signal, func) in [
        (14, Signal::Uart(0, UartSignal::Tx), 4),
        (15, Signal::Uart(0, UartSignal::Rx), 4),
        (2, Signal::I2c(1, I2cSignal::Sda), 3),
        (3, Signal::I2c(1, I2cSignal::Scl), 3),
        (11, Signal::Spi(0, SpiSignal::Sclk), 0),
        (10, Signal::Spi(0, SpiSignal::Mosi), 0),
        (9, Signal::Spi(0, SpiSignal::Miso), 0),
    ] {
        let i = routes.iter().position(|r| *r == (pin, signal)).unwrap();
        assert_eq!(funcs[i], func);
    }
}

// Linux describes peripheral families rather than individual signal roles.
fn linux_function(signal: Signal) -> String {
    match signal {
        Signal::None => "_".into(),
        Signal::Uart(0, UartSignal::IrRx | UartSignal::IrTx) => "ir".into(),
        Signal::Uart(0, UartSignal::Ri) => "ri0".into(),
        Signal::Uart(0, UartSignal::Dtr) => "dtr0".into(),
        Signal::Uart(0, UartSignal::Dcd) => "dcd0".into(),
        Signal::Uart(0, UartSignal::Dsr) => "dsr0".into(),
        Signal::Uart(n, _) => format!("uart{n}"),
        Signal::I2c(n, _) => format!("i2c{n}"),
        Signal::Spi(n, _) => format!("spi{n}"),
        Signal::Pwm(n, _) => format!("pwm{n}"),
        Signal::I2s(n, _) => format!("i2s{n}"),
        Signal::Sdio(n, _) => format!("sd{n}"),
        Signal::Dpi(_) => "dpi".into(),
        Signal::Gpclk(n) => format!("gpclk{n}"),
        Signal::MipiDsiTe(n) => format!("dsi{n}_te_ext"),
        Signal::AudioOut(_) => "aaud".into(),
        Signal::AudioIn(_) => "mic".into(),
        Signal::SysRio(_) => "gpio".into(),
        Signal::ProcRio(_) => "proc_rio".into(),
        Signal::Pio(_) => "pio".into(),
    }
}

/// Rows of `data/pinmux/linux-functions.txt`: GPIO number, then nine function names.
fn rows(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect()
}

fn linux_rows() -> Vec<Vec<String>> {
    rows(&fs::read_to_string(root().join("data/pinmux/linux-functions.txt")).unwrap())
}

#[test]
fn table_agrees_with_linux_function_names() {
    let linux = linux_rows();
    assert_eq!(linux.len(), 28);
    for (pin, row) in linux.iter().enumerate() {
        assert_eq!(row.len(), 10, "GPIO{pin}");
        assert_eq!(row[0], pin.to_string());
        for (func, &signal) in rp1_pinmux::BANK0[pin].iter().enumerate() {
            assert_eq!(linux_function(signal), row[func + 1], "GPIO{pin}/a{func}");
        }
    }
}

/// `rp1_pinmux::linux_signal` resolves every Linux name as the driver does: the first FUNCSEL
/// of that family, or `altN` directly.
#[test]
fn linux_signal_follows_the_linux_function_names() {
    for (pin, row) in linux_rows().iter().enumerate() {
        let names = &row[1..];
        for (func, name) in names.iter().enumerate() {
            let first = names.iter().position(|n| n == name).unwrap();
            let want = (name != "_").then_some(rp1_pinmux::BANK0[pin][first]);
            if name != "_" {
                assert_eq!(
                    rp1_pinmux::linux_signal(pin as u8, name),
                    want,
                    "GPIO{pin} {name}"
                );
            }
            let alt = format!("alt{func}");
            let want = (func != 5 && name != "_").then_some(rp1_pinmux::BANK0[pin][func]);
            assert_eq!(
                rp1_pinmux::linux_signal(pin as u8, &alt),
                want,
                "GPIO{pin} {alt}"
            );
        }
        for name in ["_", "", "uart", "uart10", "alt9", "alt", "spi9", "nothing"] {
            assert_eq!(
                rp1_pinmux::linux_signal(pin as u8, name),
                None,
                "GPIO{pin} {name}"
            );
        }
    }
    assert_eq!(rp1_pinmux::linux_signal(28, "gpio"), None);
}

/// Optional: re-derive the checked-in names from a local pinctrl-rp1.c.
#[test]
fn linux_names_match_the_driver_source_when_provided() {
    let Some(path) = std::env::var_os("RP1_LINUX_PINCTRL") else {
        eprintln!("set RP1_LINUX_PINCTRL to pinctrl-rp1.c to run the Linux source comparison");
        return;
    };
    let source = fs::read_to_string(path).unwrap();
    let derived: Vec<_> = source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("PIN("))
        .map(|row| {
            row.trim_end_matches(',')
                .trim_end_matches(')')
                .split(',')
                .map(|f| f.trim().to_string())
                .collect::<Vec<_>>()
        })
        .filter(|row| row[0].parse::<usize>().is_ok_and(|pin| pin < 28))
        .collect();
    assert_eq!(derived, linux_rows());

    // `LEGACY_MAP(n, alt0, .., alt5)` rows against `rp1_pinmux::linux_legacy_function`.
    let legacy: Vec<Vec<String>> = source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("LEGACY_MAP("))
        .map(|row| {
            row.trim_end_matches(',')
                .trim_end_matches(')')
                .split(',')
                .map(|f| f.trim().to_string())
                .collect()
        })
        .collect();
    assert_eq!(legacy.len(), 28);
    for row in legacy {
        let pin: u8 = row[0].parse().unwrap();
        for (alt, fsel) in [4, 5, 6, 7, 3, 2].into_iter().enumerate() {
            let want = (row[alt + 1] != "_").then_some(row[alt + 1].as_str());
            assert_eq!(
                rp1_pinmux::linux_legacy_function(pin, fsel),
                want,
                "GPIO{pin} ALT{alt}"
            );
        }
    }
}

#[test]
fn rejects_chip_selects_absent_from_each_spi_instance() {
    for (spi, first_missing) in [(4, 1), (0, 4), (1, 3), (2, 2), (3, 2), (5, 2)] {
        let mut invalid = bank();
        let signal = format!("SPI{spi}_CSn[{first_missing}]");
        invalid.pins[8].functions[8] = signal.clone();
        let error = invalid.validate().unwrap_err().to_string();
        assert!(
            error.contains(&format!("GPIO8/a8: unknown signal {signal}")),
            "{error}"
        );
    }
}

#[test]
fn a_misplaced_check_flag_cannot_write_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("generated.rs");
    fs::write(&output, "// previous\n").unwrap();
    let done = Command::new(env!("CARGO_BIN_EXE_rp1-regdb"))
        .arg("generate-pinmux")
        .arg(root().join("data/pinmux/bank0.toml"))
        .args(["generated.rs", "--check"])
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(!done.status.success());
    assert!(String::from_utf8_lossy(&done.stderr).contains("usage:"));
    assert_eq!(fs::read_to_string(&output).unwrap(), "// previous\n");
    assert!(!temp.path().join("--check").exists());
}

#[test]
#[cfg(unix)]
fn formatter_failure_preserves_pinmux_output() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let formatter = temp.path().join("rustfmt");
    let output = temp.path().join("generated.rs");
    let hal = temp.path().join("hal.rs");
    fs::write(&output, "// previous\n").unwrap();
    for status in [None, Some(1)] {
        if let Some(code) = status {
            fs::write(&formatter, format!("#!/bin/sh\nexit {code}\n")).unwrap();
            fs::set_permissions(&formatter, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let done = Command::new(env!("CARGO_BIN_EXE_rp1-regdb"))
            .arg("generate-pinmux")
            .arg(root().join("data/pinmux/bank0.toml"))
            .args([&output, &hal])
            .env("PATH", temp.path())
            .output()
            .unwrap();
        assert!(!done.status.success());
        let stderr = String::from_utf8_lossy(&done.stderr);
        let expected = if status.is_some() {
            "rustfmt failed"
        } else {
            "running rustfmt"
        };
        assert!(stderr.contains(expected), "{stderr}");
        assert_eq!(fs::read_to_string(&output).unwrap(), "// previous\n");
        assert!(!hal.exists());
    }
}
