//! `stack-paths <firmware.elf> [--root <symbol>]...`: static stack bounds of the proc0 platform
//! handlers and `S_plat` (contract §5.5). The roots are proc0's IRQ57, IRQ53, HardFault,
//! MemManage, BusFault, UsageFault and NMI vectors, plus any `--root`. Exits non-zero unless every root has a bound, `S_plat`
//! fits in the image's platform margin (`__stack_margin0`, which rp1-build adds to proc0's
//! stack), proc0's stack (`__stack_size0`) is larger than that margin, and both cores
//! pass the configurable fault vector, entry and startup checks (P2e/P5). When proc1 serves
//! SCMI (rp1-build sets `__stack_margin1` then), proc1's IO_BANK1 server and fault vectors are
//! bounded the same way against `__stack_margin1` (`stack_static1=` line).
//! `--scmi-wrappers <proc0 symbol> <proc1 symbol>` also bounds the fixture's replacement IRQ57
//! and IO_BANK1 vectors. Each verdict uses the larger bound of the linked and wrapper roots.
//! `--size` first prints the image's size report ([`stack_paths::size`]).
//! `--cut <symbol>` (diagnostic) counts calls to that function as 0 bytes and noreturn; the
//! result is then `stack_static=DIAG`, never PASS, and the exit status is non-zero.
//! `RP1_OBJDUMP` overrides the disassembler (default `arm-none-eabi-objdump`).

use object::{Object, ObjectSection};
use stack_paths::{Handlers, Proc0Stack, Proc1Handlers, Program, verdict, verdict1};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: stack-paths <firmware.elf> [--root <symbol>]... [--scmi-wrappers <proc0 symbol> <proc1 symbol>] [--cut <symbol>]... [--size]";

/// The proc0 vector slots that are roots, with their names on the `stack root=` lines.
const VECTORS: [(usize, &str); 7] = [
    (16 + 57, "irq57"),
    (16 + 53, "irq53"),
    (3, "hardfault"),
    (4, "memmanage"),
    (5, "busfault"),
    (6, "usagefault"),
    (2, "nmi"),
];
/// The proc1 vector slots that are roots when proc1 serves SCMI.
const VECTORS1: [(usize, &str); 6] = [
    (16 + 1, "io_bank1"),
    (3, "hardfault"),
    (4, "memmanage"),
    (5, "busfault"),
    (6, "usagefault"),
    (2, "nmi"),
];
/// rp1-rt's handler of every exception the platform does not handle.
const DEFAULT_HANDLER: &str = "__rp1_default";

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("stack-paths: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut elf = None;
    let mut extra = Vec::new();
    let mut cut_names = Vec::new();
    let mut size = false;
    let mut wrappers = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => extra.push(args.next().ok_or(USAGE)?),
            "--cut" => cut_names.push(args.next().ok_or(USAGE)?),
            "--size" => size = true,
            "--scmi-wrappers" if wrappers.is_none() => {
                wrappers = Some([args.next().ok_or(USAGE)?, args.next().ok_or(USAGE)?]);
            }
            _ if elf.is_none() && !a.starts_with('-') => elf = Some(a),
            _ => return Err(USAGE.into()),
        }
    }
    let elf = elf.ok_or(USAGE)?;
    let bytes = std::fs::read(&elf)?;
    let file = object::File::parse(&*bytes)?;
    let symbol = |name| -> Result<u32, String> {
        let v = stack_paths::size::symbol(&file, name)?;
        u32::try_from(v).map_err(|_| format!("{name} out of range"))
    };
    let stack = Proc0Stack {
        stack0: symbol("__stack_size0")?,
        margin: symbol("__stack_margin0")?,
    };
    if size {
        let report = stack_paths::size::Size::of(&file)?;
        for line in report.lines() {
            println!("{line}");
        }
    }
    let section = file.section_by_name(".vectors").ok_or("missing .vectors")?;
    let vectors = section.data()?;
    let vector = |core: usize, slot: usize| -> Result<u32, String> {
        let base = u64::from(symbol(if core == 0 {
            "__vectors0"
        } else {
            "__vectors1"
        })?);
        let offset = base
            .checked_sub(section.address())
            .ok_or("invalid vector base")?;
        let start = usize::try_from(offset).map_err(|_| "vector offset out of range")? + slot * 4;
        let b = vectors.get(start..start + 4).ok_or("short vector table")?;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    };
    let objdump = std::env::var_os("RP1_OBJDUMP").unwrap_or_else(|| "arm-none-eabi-objdump".into());
    let out = Command::new(objdump)
        .args(["-d", "--no-show-raw-insn"])
        .arg(&elf)
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
    }
    let program = Program::parse(&String::from_utf8(out.stdout)?);
    let mut exception_vectors = [[0; 7]; 2];
    for (core, words) in exception_vectors.iter_mut().enumerate() {
        for (slot, word) in words.iter_mut().enumerate() {
            *word = vector(core, slot)?;
        }
    }
    if let Err(f) = program.check_exceptions(exception_vectors) {
        println!("stack_static=FAIL reason={} at={}", f.reason, f.at);
        return Ok(false);
    }
    println!("stack_fault_setup=PASS");

    let scmi_core = scmi_core(&file)?;
    if wrappers.is_some() && scmi_core != 1 {
        return Err("SCMI wrappers require a proc1 SCMI server".into());
    }
    let mut cut = std::collections::HashSet::new();
    for name in &cut_names {
        cut.insert(
            program
                .address_of(name)
                .ok_or_else(|| format!("no function {name}"))?,
        );
    }
    let mut roots = Vec::new();
    for (slot, label) in VECTORS {
        roots.push((vector(0, slot)?, label));
    }
    for name in &extra {
        let address = program
            .address_of(name)
            .ok_or_else(|| format!("no function {name}"))?;
        roots.push((address, "extra"));
    }
    let mut bytes = Vec::new();
    let mut failure = None;
    for &(address, label) in &roots {
        let name = program.name_at(address).unwrap_or("?");
        match program.bound_cut(address, &cut) {
            Ok(b) => {
                println!("stack root={name} vector={label} bytes={}", b.bytes);
                bytes.push(b.bytes);
            }
            Err(f) => {
                failure.get_or_insert_with(|| {
                    format!(
                        "stack_static=FAIL reason={} at={} root={name}",
                        f.reason, f.at
                    )
                });
            }
        }
    }
    if let Some(line) = failure {
        println!("{line}");
        return Ok(false);
    }
    // NMI preempts every other handler, so a real NMI handler adds its bound and one frame. The
    // default handler there is not counted: the platform enables no NMI source (HYP).
    let default = stack_paths::size::symbol(&file, DEFAULT_HANDLER).ok();
    let nmi = (default.map(|a| a & !1) != Some(u64::from(vector(0, 2)? & !1))).then_some(bytes[6]);
    let wrapper_bound = |core: usize, initial: u32| {
        let Some(names) = &wrappers else {
            return Ok(initial);
        };
        let name = &names[core];
        let address = program
            .address_of(name)
            .ok_or_else(|| format!("no function {name}"))?;
        let b = program.bound_cut(address, &cut).map_err(|f| {
            format!(
                "unbounded proc{core} SCMI wrapper {name}: {} at {}",
                f.reason, f.at
            )
        })?;
        println!(
            "stack root={name} vector=proc{core}-scmi-wrapper bytes={}",
            b.bytes
        );
        Ok::<_, String>(initial.max(b.bytes))
    };
    let handlers = Handlers {
        h57: wrapper_bound(0, bytes[0])?,
        h53: bytes[1],
        hhard: bytes[2],
        hfault: bytes[3].max(bytes[4]).max(bytes[5]),
        hnmi: nmi,
    };
    let (pass, line) = verdict(&handlers, stack, !cut.is_empty());
    println!("{line}");
    println!("stack_services scmi=proc{scmi_core}");
    // proc1's platform part exists exactly when proc1 serves SCMI.
    let margin1 = symbol("__stack_margin1").unwrap_or(0);
    if scmi_core == 0 {
        return Ok(pass);
    }
    if margin1 == 0 {
        println!("stack_static1=FAIL reason=no-margin1");
        return Ok(false);
    }
    let mut bytes = Vec::new();
    for (slot, label) in VECTORS1 {
        let address = vector(1, slot)?;
        let name = program.name_at(address).unwrap_or("?");
        match program.bound_cut(address, &cut) {
            Ok(b) => {
                println!("stack root={name} vector=proc1-{label} bytes={}", b.bytes);
                bytes.push(b.bytes);
            }
            Err(f) => {
                println!(
                    "stack_static1=FAIL reason={} at={} root={name}",
                    f.reason, f.at
                );
                return Ok(false);
            }
        }
    }
    let nmi = (default.map(|a| a & !1) != Some(u64::from(vector(1, 2)? & !1))).then_some(bytes[5]);
    let handlers = Proc1Handlers {
        hscmi: wrapper_bound(1, bytes[0])?,
        hhard: bytes[1],
        hfault: bytes[2].max(bytes[3]).max(bytes[4]),
        hnmi: nmi,
    };
    let (pass1, line) = verdict1(
        &handlers,
        symbol("__stack_size1")?,
        margin1,
        !cut.is_empty(),
    );
    println!("{line}");
    Ok(pass && pass1)
}

/// The SCMI serving core the NOTE's SERVICES record names; proc0 without the record.
fn scmi_core(file: &object::File<'_>) -> Result<u8, Box<dyn std::error::Error>> {
    use rp1_proto::note;
    let section = file
        .section_by_name(".note.rp1")
        .ok_or("missing .note.rp1")?;
    let invalid = |e: rp1_proto::note::Error| format!("invalid NOTE: {e}");
    let note =
        note::Note::parse(note::descriptor(section.data()?).map_err(invalid)?).map_err(invalid)?;
    let services = note
        .get(note::SERVICES)
        .map(|r| note::Services::parse(r.value));
    Ok(services
        .transpose()
        .map_err(invalid)?
        .map_or(0, |s| s.scmi_core))
}
