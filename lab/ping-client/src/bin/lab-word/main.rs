//! Checked guest access to firmware-declared LAB words.
use rp1_linux::fixture::LabWords;
use rp1_proto::{lab, note};
use std::process::ExitCode;

#[derive(Debug, PartialEq)]
enum Command {
    Check,
    Read(usize),
    Write(usize, u32),
    WriteBuffer(usize, usize, u32),
}

fn number(value: &str) -> Option<u32> {
    match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    }
}

fn slot(name: &str) -> Option<usize> {
    match name {
        "ready" => Some(lab::slot(0x24)),
        "command" => Some(lab::slot(0x28)),
        "reply" => Some(lab::slot(0x2c)),
        "nonce" => Some(lab::slot(0x30)),
        "control" => Some(lab::slot(0x34)),
        _ => None,
    }
}

fn parse(args: &[&str]) -> Option<Command> {
    Some(match args {
        ["check"] => Command::Check,
        ["read", s] => Command::Read(slot(s)?),
        ["write", s, v] => Command::Write(slot(s)?, number(v)?),
        ["write-buffer", "control", off, v] => {
            Command::WriteBuffer(slot("control")?, number(off)? as usize, number(v)?)
        }
        _ => return None,
    })
}

fn run(cmd: Command) -> Result<(), rp1_linux::Error> {
    let words = LabWords::open()?;
    match cmd {
        Command::Check => println!("{:#x} {:#x} {}", lab::START, note::VERSION, words.epoch()),
        Command::Read(s) => println!("0x{:08X}", words.read(s)?),
        Command::Write(s, v) => words.write(s, v)?,
        Command::WriteBuffer(desc, off, v) => words.write_buffer(desc, off, v)?,
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Some(cmd) = parse(&args.iter().map(String::as_str).collect::<Vec<_>>()) else {
        eprintln!(
            "usage: lab-word check | read SLOT | write SLOT VALUE | write-buffer control OFF VALUE"
        );
        return ExitCode::FAILURE;
    };
    match run(cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lab-word: {e}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn accepts_named_slots_and_word_values_only() {
    assert_eq!(parse(&["check"]), Some(Command::Check));
    assert_eq!(parse(&["read", "nonce"]), Some(Command::Read(0x3ed0)));
    assert_eq!(
        parse(&["write", "command", "0xffffffff"]),
        Some(Command::Write(0x3ec8, u32::MAX))
    );
    assert_eq!(
        parse(&["write-buffer", "control", "4", "12"]),
        Some(Command::WriteBuffer(0x3ed4, 4, 12))
    );
    for args in [
        &["write", "0x28", "1"][..],
        &["write", "reply", "4294967296"],
        &["read", "unknown"],
        &["write-buffer", "command", "0", "1"],
        &["check", "1"],
    ] {
        assert_eq!(parse(args), None);
    }
}
