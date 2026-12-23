mod c_header;

use cargo_rp1::memory::{DSRAM_BYTES, IMAGE_BYTES, ISRAM_BYTES};
use std::path::{Path, PathBuf};
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|s| s == "rp1") {
        args.remove(0);
    }
    const USAGE: &str = "usage: cargo rp1 check <firmware.elf> [--dtb <base.dtb> [--allow-boot-disable]] [--require-link-wake] [--require-note-version <n>] [--require-source <commit>] [--hot-exits <n>] [--hot-indirect <n>] [--hot-candidates <n>] [--handlers-outside-isram <n>] [--budget <budgets.toml> <name>]\n       \
        cargo rp1 bundle <firmware.elf> --kernel <Image[.gz]> [--initramfs <file>] \
        [--loader <rp1boot.img>] [--cmdline <args>] [--config-extra <line>]... --out <dir>\n       \
        cargo rp1 c-header --types <package> [--features <features>] [--no-default-features]\n       \
        cargo rp1 isram-plan <firmware.elf> [--out <plan.x>]\n       \
        cargo rp1 build <cargo build arguments> (two-stage link with automatic ISRAM placement)";
    if args.first().is_some_and(|s| s == "c-header") {
        return c_header::run(&args[1..]).map_err(|e| format!("{e}\n{USAGE}").into());
    }
    if args.first().is_some_and(|s| s == "isram-plan") {
        return isram_plan(&args[1..]).map_err(|e| format!("{e}\n{USAGE}").into());
    }
    if args.first().is_some_and(|s| s == "build") {
        return build(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "bundle") {
        return bundle(&args[1..]).map_err(|e| format!("{e}\n{USAGE}").into());
    }
    if args.first().is_none_or(|a| a != "check") {
        return Err(USAGE.into());
    }
    let check = cargo_rp1::parse_check_args(&args[1..]).map_err(|e| format!("{e}\n{USAGE}"))?;
    let objdump = objdump();
    let firmware = std::fs::read(&check.elf)?;
    let report = cargo_rp1::check(&firmware, Path::new(&objdump))?;
    check.require.check(&report)?;
    if let Some(base) = &check.dtb {
        // Same code as the loader (rp1boot): apply, resolve, disable, recheck.
        for line in
            cargo_rp1::check_dtb(&firmware, &std::fs::read(base)?, check.allow_boot_disable)?
        {
            println!("{line}");
        }
    }
    println!(
        "STATIC: image {}/{IMAGE_BYTES} B, ISRAM {}/{ISRAM_BYTES} B, DSRAM {}/{DSRAM_BYTES} B ({} + declared stacks {:?}), link page {} B; {} exclusive instructions checked",
        report.image_bytes,
        report.isram_bytes,
        report.dsram_and_stack(),
        report.dsram_bytes,
        report.stack_bytes,
        report.link_page_bytes,
        report.exclusive_instructions
    );
    if let Some(services) = report.services {
        println!("STATIC: {}", cargo_rp1::services_line(services));
    }
    if let Some(resident) = &report.resident {
        println!(
            "STATIC: resident part {} functions, {} direct calls to code that is not resident, {} functions reached that are not resident",
            resident.functions.len(),
            resident.calls_out.len(),
            resident.reached.len()
        );
        if let Some(n) = resident.safety_path {
            println!(
                "STATIC: safety outputs' resident path {n} functions from the two SysTick handlers (and __rp1_safety_end when it is a function), all resident"
            );
        }
        if !resident.calls_out.is_empty() {
            println!(
                "warning: {} direct calls from resident code to code that is not resident:",
                resident.calls_out.len()
            );
            for (caller, callee) in &resident.calls_out {
                println!("  {caller} -> {callee}");
            }
        }
    }
    let hot = &report.hot_exits;
    let kinds = hot.kinds();
    let what = cargo_rp1::hot_exits::Limits::WHAT;
    let counts: Vec<String> = (0..4)
        .map(|i| format!("{} {}", kinds[i].0, what[i]))
        .collect();
    println!("STATIC: {}", counts.join(", "));
    for line in kinds.iter().flat_map(|(_, lines)| lines) {
        println!("  {line}");
    }
    for handler in hot
        .handlers
        .iter()
        .filter(|h| h.kind != cargo_rp1::hot_exits::HandlerKind::Counted)
    {
        println!("  {}", handler.line());
    }
    if let Some((file, name)) = &check.budget {
        println!(
            "{}",
            cargo_rp1::budget::Budget::read(file, name)?.check(&report)?
        );
    }
    Ok(())
}
/// `cargo rp1 bundle`: check the ELF, then write the boot set for rp1boot.
fn bundle(args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let (mut elf, mut kernel, mut initramfs, mut loader, mut out) = (None, None, None, None, None);
    let (mut cmdline, mut extra) = (String::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a:?} needs a value"));
        match a.to_str() {
            Some("--kernel") => kernel = Some(PathBuf::from(value()?)),
            Some("--initramfs") => initramfs = Some(PathBuf::from(value()?)),
            Some("--loader") => loader = Some(PathBuf::from(value()?)),
            Some("--out") => out = Some(PathBuf::from(value()?)),
            Some("--cmdline") => cmdline = value()?.to_str().ok_or("non-UTF-8 cmdline")?.into(),
            Some("--config-extra") => extra.push(
                value()?
                    .to_str()
                    .ok_or("non-UTF-8 config line")?
                    .to_string(),
            ),
            _ if elf.is_none() => elf = Some(PathBuf::from(a)),
            _ => return Err(format!("unexpected argument {a:?}").into()),
        }
    }
    let (elf, kernel, out) = (
        elf.ok_or("missing firmware ELF")?,
        kernel.ok_or("missing --kernel")?,
        out.ok_or("missing --out")?,
    );
    let objdump = objdump();
    let firmware = std::fs::read(&elf)?;
    cargo_rp1::check(&firmware, Path::new(&objdump))?;
    let initramfs = initramfs.map(std::fs::read).transpose()?;
    let set = cargo_rp1::boot::assemble(&cargo_rp1::boot::Input {
        firmware: &firmware,
        kernel: &std::fs::read(&kernel)?,
        initramfs: initramfs.as_deref(),
        cmdline: &cmdline,
        config_extra: &extra,
    })?;
    let loader = loader.map(std::fs::read).transpose()?;
    print!(
        "{}",
        cargo_rp1::boot::write(&out, &set, &firmware, loader.as_deref())?
    );
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("cargo-rp1: {e}");
        std::process::exit(1);
    }
}

fn objdump() -> std::ffi::OsString {
    std::env::var_os("RP1_OBJDUMP").unwrap_or_else(|| "arm-none-eabi-objdump".into())
}
fn print_plan(plan: &cargo_rp1::isram::Plan) {
    for (name, size) in &plan.functions {
        println!("  isram+ {size:5} {name}");
    }
    for name in &plan.cold {
        println!("  stays (#[cold]) {name}");
    }
    for name in &plan.panic_fmt {
        println!("  stays (panic/fmt) {name}");
    }
    for name in &plan.pre_isram {
        println!("  stays (runs before ISRAM is copied) {name}");
    }
    for name in &plan.merged {
        println!("  stays (merged with another symbol) {name}");
    }
    println!(
        "STATIC: ISRAM plan {} functions, {} B now + {} B planned = {}/{} B",
        plan.functions.len(),
        plan.current_bytes,
        plan.planned_bytes,
        plan.total_bytes(),
        cargo_rp1::memory::ISRAM_BYTES
    );
}
/// `cargo rp1 isram-plan`: print the automatic placement for a linked ELF.
fn isram_plan(args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let elf = PathBuf::from(args.first().ok_or("missing ELF")?);
    let plan = cargo_rp1::isram::plan(&elf, Path::new(&objdump()))?;
    print_plan(&plan);
    match (args.get(1).and_then(|a| a.to_str()), args.get(2)) {
        (Some("--out"), Some(out)) => std::fs::write(out, plan.fragment())?,
        (None, None) => {}
        _ => return Err("unexpected isram-plan arguments".into()),
    }
    Ok(())
}
/// An RP1 executable from cargo's JSON messages and the `OUT_DIR` of its package's build script.
#[derive(Debug, PartialEq)]
struct Rp1Executable {
    elf: PathBuf,
    out_dir: Option<PathBuf>,
}
/// The RP1 executables in cargo's JSON messages, one message per line.
/// `dirs` are the build's target and build directories (see `cargo_dirs`).
fn rp1_executables(
    messages: &str,
    dirs: &[PathBuf],
) -> Result<Vec<Rp1Executable>, Box<dyn std::error::Error>> {
    let mut elves = Vec::new();
    let mut out_dirs: std::collections::HashMap<String, Vec<PathBuf>> = Default::default();
    for line in messages.lines() {
        // Cargo's messages are JSON objects; anything else on stdout is not from cargo.
        if !line.starts_with('{') {
            continue;
        }
        let message: serde_json::Value = serde_json::from_str(line)?;
        let package = message["package_id"].as_str().map(str::to_owned);
        if message["reason"] == "build-script-executed"
            && let (Some(package), Some(dir)) = (package.clone(), message["out_dir"].as_str())
        {
            out_dirs
                .entry(package)
                .or_default()
                .push(PathBuf::from(dir));
        } else if let Some(path) = message["executable"].as_str()
            && path.contains("thumbv7m-none-eabi")
        {
            elves.push((PathBuf::from(path), package));
        }
    }
    Ok(elves
        .into_iter()
        .map(|(elf, package)| Rp1Executable {
            out_dir: package.and_then(|p| target_out_dir(&elf, dirs, out_dirs.get(&p)?)),
            elf,
        })
        .collect())
}
/// The build-script `OUT_DIR` of the RP1 unit among a package's units. A package can also be
/// built for the host (for example as a build dependency) with the same package id; Cargo puts
/// target units under `<target or build directory>/thumbv7m-none-eabi/` and host units outside
/// it. The directories are the executable's own (`<target>/thumbv7m-none-eabi/<profile>/<elf>`)
/// and `dirs`. `None` unless exactly one candidate lies under one of them.
fn target_out_dir(elf: &Path, dirs: &[PathBuf], candidates: &[PathBuf]) -> Option<PathBuf> {
    const TRIPLE: &str = "thumbv7m-none-eabi";
    let mut prefixes: Vec<PathBuf> = dirs.iter().map(|d| d.join(TRIPLE)).collect();
    if let Some(dir) = elf.parent().and_then(Path::parent)
        && dir.file_name().is_some_and(|n| n == TRIPLE)
    {
        prefixes.push(dir.to_path_buf());
    }
    let mut target = candidates
        .iter()
        .filter(|dir| prefixes.iter().any(|p| dir.starts_with(p)));
    match (target.next(), target.next()) {
        (Some(one), None) => Some(one.clone()),
        _ => None,
    }
}
/// The line naming the udev rules that rp1-build generated for the firmware's UIO nodes, if any.
fn udev_rules_line(out_dir: &Path) -> Option<String> {
    let path = out_dir.join("70-rp1.rules");
    let rules = std::fs::read_to_string(&path).ok()?;
    let group = rules
        .split("GROUP=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next());
    Some(match group {
        Some(group) => format!("udev rules for group {group}: {}", path.display()),
        None => format!("udev rules: {}", path.display()),
    })
}
/// The target and build directories of the build that `args` describe, from `cargo metadata`
/// with the same manifest and configuration arguments. Empty if cargo cannot say.
fn cargo_dirs(args: &[std::ffi::OsString]) -> Vec<PathBuf> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = std::process::Command::new(cargo);
    cmd.args(["metadata", "--format-version", "1", "--no-deps"]);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let text = a.to_string_lossy();
        if text == "--manifest-path" || text == "--config" {
            cmd.arg(a).args(it.next());
        } else if text.starts_with("--manifest-path=") || text.starts_with("--config=") {
            cmd.arg(a);
        }
    }
    let Ok(out) = cmd.stderr(std::process::Stdio::null()).output() else {
        return Vec::new();
    };
    let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    ["target_directory", "build_directory"]
        .iter()
        .filter_map(|key| metadata[key].as_str().map(PathBuf::from))
        .collect()
}
/// Run `cargo build` and return the RP1 executable it produced (exactly one).
fn cargo_build(
    args: &[std::ffi::OsString],
    plan: Option<&Path>,
) -> Result<Rp1Executable, Box<dyn std::error::Error>> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = std::process::Command::new(cargo);
    cmd.arg("build")
        .arg("--message-format=json-render-diagnostics")
        .args(args);
    match plan {
        Some(p) => cmd.env("RP1_ISRAM_PLAN", p),
        None => cmd.env_remove("RP1_ISRAM_PLAN"),
    };
    let out = cmd.stderr(std::process::Stdio::inherit()).output()?;
    if !out.status.success() {
        return Err("cargo build failed".into());
    }
    let elves = rp1_executables(&String::from_utf8(out.stdout)?, &cargo_dirs(args))?;
    let mut elves = elves.into_iter();
    match (elves.next(), elves.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => Err("no thumbv7m-none-eabi executable built (pass --target thumbv7m-none-eabi -p <firmware>)".into()),
        (Some(_), Some(_)) => Err("more than one RP1 executable; select one with -p".into()),
    }
}
/// `cargo rp1 build`: first link, plan from its call graph, second link with the plan, then
/// check that every planned function landed in ISRAM and the budgets hold.
fn build(args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let objdump = objdump();
    let first = cargo_build(args, None)?.elf;
    let plan = cargo_rp1::isram::plan(&first, Path::new(&objdump))?;
    print_plan(&plan);
    if plan.total_bytes() > cargo_rp1::memory::ISRAM_BYTES {
        return Err(format!(
            "ISRAM plan {} B exceeds {} B; mark large callees #[rp1_rt::cold] or drop #[isram] roots",
            plan.total_bytes(),
            cargo_rp1::memory::ISRAM_BYTES
        )
        .into());
    }
    let fragment = first.with_extension("isram.x");
    std::fs::write(&fragment, plan.fragment())?;
    let built = cargo_build(args, Some(&fragment))?;
    let second = built.elf;
    let firmware = std::fs::read(&second)?;
    cargo_rp1::isram::verify(&firmware, &plan)?;
    let report = cargo_rp1::check(&firmware, Path::new(&objdump))?;
    println!(
        "STATIC: {} built with automatic ISRAM placement (plan {}): image {}/{IMAGE_BYTES} B, ISRAM {}/{ISRAM_BYTES} B, DSRAM {}/{DSRAM_BYTES} B with the declared stack",
        second.display(),
        fragment.display(),
        report.image_bytes,
        report.isram_bytes,
        report.dsram_and_stack()
    );
    if let Some(line) = built.out_dir.as_deref().and_then(udev_rules_line) {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_come_from_decoded_cargo_messages() {
        // What cargo prints for a target directory named `a "b" \c`, between a host artifact, a
        // library, a message whose text only mentions the key, and a line that is not JSON.
        let messages = r#"{"reason":"compiler-artifact","target":{"name":"build-script-build"},"executable":"/w/target/release/build/fw-1/build-script-build","fresh":false}
{"reason":"compiler-artifact","target":{"name":"rp1_hal"},"filenames":["/w/a \"b\" \\c/thumbv7m-none-eabi/release/librp1_hal.rlib"],"executable":null,"fresh":true}
{"reason":"compiler-message","message":{"rendered":"note: \"executable\":\"/w/thumbv7m-none-eabi/fake\""}}
warning: not a message
{"reason":"compiler-artifact","target":{"name":"fw"},"executable":"/w/a \"b\" \\c/thumbv7m-none-eabi/release/f\u00e9","fresh":false}
{"reason":"build-finished","success":true}
"#;
        assert_eq!(
            rp1_executables(messages, &[]).unwrap(),
            [Rp1Executable {
                elf: PathBuf::from(r#"/w/a "b" \c/thumbv7m-none-eabi/release/fé"#),
                out_dir: None,
            }]
        );
        assert!(rp1_executables("{\"executable\":", &[]).is_err());
    }

    #[test]
    fn executables_carry_the_out_dir_of_their_package() {
        // The firmware's build script ran (or was replayed as fresh) for the same package; a
        // dependency's build script has its own package id.
        let messages = r#"{"reason":"build-script-executed","package_id":"path+file:///w/rp1-build#0.1.0","out_dir":"/w/t/release/build/rp1-build-2/out"}
{"reason":"build-script-executed","package_id":"path+file:///w/firmware#0.1.0","out_dir":"/w/t/thumbv7m-none-eabi/release/build/firmware-1/out"}
{"reason":"compiler-artifact","package_id":"path+file:///w/firmware#0.1.0","executable":"/w/t/thumbv7m-none-eabi/release/firmware","fresh":true}
"#;
        assert_eq!(
            rp1_executables(messages, &[]).unwrap(),
            [Rp1Executable {
                elf: PathBuf::from("/w/t/thumbv7m-none-eabi/release/firmware"),
                out_dir: Some(PathBuf::from(
                    "/w/t/thumbv7m-none-eabi/release/build/firmware-1/out"
                )),
            }]
        );
    }

    #[test]
    fn the_out_dir_of_the_target_unit_is_chosen() {
        // One package id, built for the host (build dependency) and for RP1, in both orders.
        // The target directory itself lies below a directory named like the triple.
        let message = |dir: &str| {
            format!(
                r#"{{"reason":"build-script-executed","package_id":"path+file:///w/fw#0.1.0","out_dir":"{dir}"}}"#
            )
        };
        let host = message("/w/thumbv7m-none-eabi/t/release/build/fw-2/out");
        let target = message("/w/thumbv7m-none-eabi/t/thumbv7m-none-eabi/release/build/fw-1/out");
        let exe = r#"{"reason":"compiler-artifact","package_id":"path+file:///w/fw#0.1.0","executable":"/w/thumbv7m-none-eabi/t/thumbv7m-none-eabi/release/fw","fresh":true}"#;
        for messages in [
            format!("{host}\n{target}\n{exe}\n"),
            format!("{target}\n{host}\n{exe}\n"),
        ] {
            assert_eq!(
                rp1_executables(&messages, &[]).unwrap()[0].out_dir,
                Some(PathBuf::from(
                    "/w/thumbv7m-none-eabi/t/thumbv7m-none-eabi/release/build/fw-1/out"
                ))
            );
        }
        // A separate build directory counts when cargo names it; otherwise there is no line.
        let built = message("/w/b/thumbv7m-none-eabi/release/build/fw-1/out");
        let host_b = message("/w/b/release/build/fw-2/out");
        let messages = format!("{host_b}\n{built}\n{exe}\n");
        assert_eq!(rp1_executables(&messages, &[]).unwrap()[0].out_dir, None);
        assert_eq!(
            rp1_executables(&messages, &[PathBuf::from("/w/b")]).unwrap()[0].out_dir,
            Some(PathBuf::from(
                "/w/b/thumbv7m-none-eabi/release/build/fw-1/out"
            ))
        );
        // Two target candidates, or only a host one: no line rather than a guess.
        let other = target.replace("fw-1", "fw-3");
        for messages in [
            format!("{target}\n{other}\n{exe}\n"),
            format!("{host}\n{exe}\n"),
        ] {
            assert_eq!(rp1_executables(&messages, &[]).unwrap()[0].out_dir, None);
        }
    }

    #[test]
    fn udev_rules_line_names_the_generated_file_and_group() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(udev_rules_line(dir.path()), None);
        let rules = rp1_build::overlay::udev_rules("motor_io").unwrap();
        std::fs::write(dir.path().join("70-rp1.rules"), rules).unwrap();
        assert_eq!(
            udev_rules_line(dir.path()).unwrap(),
            format!(
                "udev rules for group motor_io: {}",
                dir.path().join("70-rp1.rules").display()
            )
        );
    }
}
