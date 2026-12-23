//! Build-time declaration validation and reproducible static artifacts.
pub use rp1_dt::fdt;
/// The message list macro and its types, for build scripts whose messages are scalars and arrays:
/// use `rp1_build::messages!` directly. Adding `rp1-proto` or another new crate to a firmware
/// package's `[build-dependencies]` can change the crate disambiguator and reorder functions
/// in the image.
pub use rp1_proto::messages;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
pub mod board;
mod declaration;
mod driver_irq;
mod link;
pub mod metadata;
pub mod overlay;
mod resources;
use resources::resources;
pub mod safety;
pub mod wire;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Manifest {
    package: Package,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
}
#[derive(Deserialize)]
struct Package {
    name: String,
    version: toml::Value,
    metadata: Metadata,
}
#[derive(Deserialize)]
struct Metadata {
    rp1: toml::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConditionalWaitTimer {
    alarm: metadata::Alarm,
    feature: String,
}

/// Read and validate the package declaration with feature-conditional wait timers
/// reserved as raw alarms.
pub fn declaration(path: &Path) -> Result<(String, String, metadata::Declaration)> {
    declaration_for_features(path, &[])
}

/// Read and validate the package declaration for the given active Cargo features.
pub fn declaration_for_features(
    path: &Path,
    features: &[&str],
) -> Result<(String, String, metadata::Declaration)> {
    let (name, version, declaration) =
        load_declaration(path, path, |feature| features.contains(&feature))?;
    declaration.validate()?;
    Ok((name, version, declaration))
}

/// `<NAME>` of the `CARGO_FEATURE_<NAME>` variable Cargo sets for `feature`.
fn feature_env_key(feature: &str) -> String {
    feature.to_uppercase().replace('-', "_")
}

fn load_declaration(
    path: &Path,
    package_manifest: &Path,
    feature_enabled: impl Fn(&str) -> bool,
) -> Result<(String, String, metadata::Declaration)> {
    let mut m: Manifest = toml::from_str(&fs::read_to_string(path)?)?;
    for owner in ["proc0", "proc1"] {
        let Some(core) = m
            .package
            .metadata
            .rp1
            .get_mut(owner)
            .and_then(toml::Value::as_table_mut)
        else {
            continue;
        };
        let Some(wait_timer) = core.get_mut("wait_timer").filter(|value| value.is_table()) else {
            continue;
        };
        let ConditionalWaitTimer { alarm, feature } = wait_timer
            .clone()
            .try_into()
            .map_err(|e| format!("E0: {owner}.wait_timer: {e}"))?;
        if !m.features.contains_key(&feature) {
            return Err(
                format!("E0: {owner}.wait_timer: unknown Cargo feature '{feature}'").into(),
            );
        }
        // The build script sees features only as environment keys: two features with one key
        // would let it enable this timer for the other one.
        if let Some(other) = m
            .features
            .keys()
            .find(|f| **f != feature && feature_env_key(f) == feature_env_key(&feature))
        {
            return Err(format!(
                "E0: {owner}.wait_timer: Cargo features '{feature}' and '{other}' have the same \
                 build-script name CARGO_FEATURE_{}",
                feature_env_key(&feature)
            )
            .into());
        }
        let alarm = alarm.as_str().to_string();
        if feature_enabled(&feature) {
            *wait_timer = toml::Value::String(alarm);
        } else {
            core.remove("wait_timer");
            core.entry("timer")
                .or_insert_with(|| toml::Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| format!("E0: {owner}.timer must be an array"))?
                .push(toml::Value::String(alarm));
        }
    }
    let mut d: metadata::Declaration = m.package.metadata.rp1.try_into()?;
    // A generated declaration can live in OUT_DIR, or be shared across packages.
    let manifest = package_manifest.canonicalize()?;
    d.lab = manifest
        .ancestors()
        .skip(1)
        .find(|dir| {
            fs::read_to_string(dir.join("Cargo.toml"))
                .ok()
                .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
                .is_some_and(|v| v.get("workspace").is_some())
        })
        .is_some_and(|root| manifest.starts_with(root.join("lab")));
    let version = if let Some(v) = m.package.version.as_str() {
        v.to_string()
    } else if m
        .package
        .version
        .get("workspace")
        .and_then(toml::Value::as_bool)
        == Some(true)
    {
        path.parent()
            .ok_or("manifest has no parent")?
            .ancestors()
            .find_map(|dir| {
                let v: toml::Value =
                    toml::from_str(&fs::read_to_string(dir.join("Cargo.toml")).ok()?).ok()?;
                v.get("workspace")?
                    .get("package")?
                    .get("version")?
                    .as_str()
                    .map(str::to_string)
            })
            .ok_or("workspace package version not found")?
    } else {
        return Err("invalid package version".into());
    };
    Ok((m.package.name, version, d))
}

/// One-line build.rs entry point. Does not touch hardware or the boot directory.
pub fn configure() -> Result<()> {
    configure_with_types(&[])
}

/// Register the schema shared by firmware, build script and clients.
pub fn configure_messages<M: rp1_proto::messages::Messages>() -> Result<()> {
    configure_with_types(&message_types::<M>()?)
}

/// Adapt the same list to an alternate manifest or the delivery fixture.
pub fn message_types<M: rp1_proto::messages::Messages>()
-> Result<Vec<(&'static str, metadata::TypeInfo)>> {
    rp1_proto::messages::validate(M::TYPES)?;
    Ok(M::TYPES
        .iter()
        .map(|&(key, ty)| {
            (
                key,
                metadata::TypeInfo {
                    size: ty.size,
                    id: ty.id,
                },
            )
        })
        .collect())
}

pub fn configure_with_types(types: &[(&str, metadata::TypeInfo)]) -> Result<()> {
    configure_with_manifest(Path::new("Cargo.toml"), types)
}

/// Configure from an RP1 manifest path relative to the firmware package.
pub fn configure_with_manifest(path: &Path, types: &[(&str, metadata::TypeInfo)]) -> Result<()> {
    configure_manifest(path, types, |_| {})
}

/// Build the lab's vector delivery image without enabling link startup.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __configure_delivery_fixture(types: &[(&str, metadata::TypeInfo)]) -> Result<()> {
    configure_manifest(Path::new("Cargo.toml"), types, |declaration| {
        declaration.delivery_fixture = true;
    })
}

fn configure_manifest(
    path: &Path,
    types: &[(&str, metadata::TypeInfo)],
    setup: impl FnOnce(&mut metadata::Declaration),
) -> Result<()> {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let path = manifest_dir.join(path);
    let (name, version, mut d) =
        load_declaration(&path, &manifest_dir.join("Cargo.toml"), |feature| {
            // Cargo supplies one CARGO_FEATURE_<NAME> to this build script per active feature.
            env::var_os(format!("CARGO_FEATURE_{}", feature_env_key(feature))).is_some()
        })?;
    setup(&mut d);
    d.types = types.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    d.validate()?;
    let out = PathBuf::from(env::var("OUT_DIR")?);
    for warning in d.warnings() {
        println!("cargo:warning={warning}");
    }
    let declaration_hash = d.declaration_hash()?;
    let git = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&manifest_dir)
        .output()?;
    let git = String::from_utf8_lossy(&git.stdout);
    let mut source = [0u8; 20];
    if git.trim().len() == 40 {
        for (i, b) in source.iter_mut().enumerate() {
            *b = u8::from_str_radix(&git[i * 2..i * 2 + 2], 16)?;
        }
    }
    let shm = d.shm_layout()?;
    let artifacts = generate_with_layout(&name, &version, &d, declaration_hash, source, &shm)?;
    fs::create_dir_all(&out)?;
    fs::write(out.join("rp1-app.dts"), &artifacts.dts)?;
    overlay::compile(&out.join("rp1-app.dts"), &out.join("rp1-app.dtbo"))?;
    // E6 (optional): predict rp1boot on the given board DTB; no host path is assumed.
    println!("cargo:rerun-if-env-changed=RP1_BOARD_DTB");
    if let Some(board) = env::var_os("RP1_BOARD_DTB").filter(|p| !p.is_empty()) {
        let board = PathBuf::from(board);
        println!("cargo:rerun-if-changed={}", board.display());
        let dtbo = fs::read(out.join("rp1-app.dtbo"))?;
        let prediction = overlay::board_dtb_check(&board, &dtbo, &artifacts.note)?;
        for line in prediction.report() {
            println!("cargo:warning={line}");
        }
    }
    fs::write(out.join("rp1-layout.x"), &artifacts.layout)?;
    // Automatic ISRAM placement (`cargo rp1 build`, second link): the plan is a list of
    // input-section rules included inside `.isram`. Without a plan the include is empty.
    println!("cargo:rerun-if-env-changed=RP1_ISRAM_PLAN");
    let plan = match env::var_os("RP1_ISRAM_PLAN") {
        Some(p) if !p.is_empty() => {
            println!("cargo:rerun-if-changed={}", PathBuf::from(&p).display());
            fs::read_to_string(&p)?
        }
        _ => String::from("/* no automatic ISRAM plan */\n"),
    };
    fs::write(out.join("rp1-isram-auto.x"), plan)?;
    fs::write(out.join("rp1-note-desc.bin"), &artifacts.note)?;
    fs::write(
        out.join("70-rp1.rules"),
        overlay::udev_rules(&d.linux.uio_group)?,
    )?;
    fs::write(out.join("rp1.rs"), resources(&d, &artifacts.note, &shm)?)?;
    // rp1-rt's link.x and rp1-pac's irq.x are compiled into rp1-build (`generate_with_layout`),
    // so a change to either rebuilds rp1-build and reruns this script.
    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rerun-if-env-changed=RP1_DTC");
    // A new commit changes the provenance record even when Cargo.toml stays identical.
    for p in git_watch_paths(&manifest_dir) {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rustc-check-cfg=cfg(rp1_log)");
    if d.log.is_some() {
        println!("cargo:rustc-cfg=rp1_log");
    }
    if env::var("TARGET")?.starts_with("thumbv7m-") {
        println!("cargo:rustc-link-search={}", out.display());
        println!("cargo:rustc-link-arg=-Trp1-layout.x");
        println!("cargo:rustc-link-arg=--nmagic");
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Files whose change means `git rev-parse HEAD` may have changed: `HEAD` itself and, on a
/// branch, the ref it points to. A commit on a branch rewrites only that ref (loose file, or
/// `packed-refs` after `git pack-refs`), never `HEAD`. A loose ref that does not exist yet is
/// watched through its nearest existing directory so its creation is noticed. Dirty working
/// trees are not part of the record (it names the commit only).
pub fn git_watch_paths(dir: &Path) -> Vec<PathBuf> {
    let git_path = |p: &str| git(dir, &["rev-parse", "--git-path", p]).map(|p| dir.join(p));
    let mut paths: Vec<PathBuf> = git_path("HEAD").into_iter().collect();
    if let Some(r) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
        if let Some(loose) = git_path(&r) {
            paths.extend(
                loose
                    .ancestors()
                    .find(|p| p.exists())
                    .map(Path::to_path_buf),
            );
        }
        paths.extend(git_path("packed-refs").filter(|p| p.exists()));
    }
    paths
}

pub struct Artifacts {
    pub note: Vec<u8>,
    pub layout: String,
    pub dts: String,
}
pub fn generate(
    name: &str,
    version: &str,
    d: &metadata::Declaration,
    hash: [u8; 32],
    source: [u8; 20],
) -> Result<Artifacts> {
    d.validate()?;
    generate_with_layout(name, version, d, hash, source, &d.shm_layout()?)
}

fn generate_with_layout(
    name: &str,
    version: &str,
    d: &metadata::Declaration,
    hash: [u8; 32],
    source: [u8; 20],
    shm: &metadata::ShmLayout<'_>,
) -> Result<Artifacts> {
    let note = wire::descriptor_with_layout(name, version, d, hash, source, shm)?;
    let layout = format!(
        "__stack_size0 = {};\n__stack_size1 = {};\n__stack_margin0 = {};\n__stack_margin1 = {};\n{}\n\
         {}{}",
        d.stack_size(0)?,
        d.stack_size(1)?,
        d.stack_margin(0),
        d.stack_margin(1),
        include_str!("../../rp1-rt/link.x"),
        custom_irq_assertions(d)?,
        include_str!("../../rp1-pac/irq.x")
    );
    let dts = overlay::dts_with_layout(d, &note, shm)?;
    Ok(Artifacts { note, layout, dts })
}

fn custom_irq_assertions(d: &metadata::Declaration) -> Result<String> {
    let mut checks = scmi_vectors(d)?;
    for (core, c) in [&d.proc0, &d.proc1].into_iter().enumerate() {
        checks.push_str(&format!(
            "PROVIDE(__rp1_p{core}_IO_BANK0_user = __rp1_default_irq);\n\
             PROVIDE(__rp1_p{core}_IO_BANK0 = __rp1_p{core}_IO_BANK0_user);\n"
        ));
        if c.systick {
            checks.push_str(&format!(
                "ASSERT(__rp1_p{core}_SysTick != __rp1_default, \"proc{core}.systick needs #[interrupt(proc{core})] fn SysTick()\");\n"
            ));
        }
        if let Some(alarm) = c.periodic_alarm() {
            let n = alarm.number();
            writeln!(
                checks,
                "ASSERT(__rp1_p{core}_TIMER_{n} != __rp1_default_irq, \"proc{core}.periodic needs #[interrupt(proc{core})] fn TIMER_{n}()\");"
            )?;
        }
        if c.custom_doorbell_handler || !c.gpio_irq.is_empty() {
            checks.push_str(&format!(
                "ASSERT(__rp1_p{core}_IO_BANK0_user != __rp1_default_irq, \"proc{core} needs a custom IO_BANK0 handler\");\n"
            ));
        }
        for irq in driver_irq::DRIVERS.iter().filter(|irq| irq.is_custom(c)) {
            if irq.line(core)?.is_none() {
                continue;
            }
            let vector = irq.vector;
            checks.push_str(&format!(
                "ASSERT(__rp1_p{core}_{vector} != __rp1_default_irq, \"proc{core} needs a custom {vector} handler\");\n"
            ));
        }
    }
    Ok(checks)
}

/// The SCMI priority of the declaration, as an `rp1_hal::scmi::Priority` expression.
fn scmi_priority(d: &metadata::Declaration) -> &'static str {
    if d.scmi_priority() == 7 {
        "::rp1_hal::scmi::Priority::Seven"
    } else {
        "::rp1_hal::scmi::Priority::Six"
    }
}

/// The code of the declared serving core (`services.scmi.core`) besides rp1-hal's IRQ57 server:
/// what a parked core does for SCMI besides promoting IRQ57 (rp1-rt's `__rp1_scmi_park`), and,
/// when proc1 serves, the relay and proc1's server as resident functions whose bodies are
/// rp1-hal's, and the check that proc1 has an entry.
fn scmi_code(d: &metadata::Declaration) -> &'static str {
    if d.scmi_core() == 1 {
        SCMI_PROC1
    } else {
        SCMI_PROC0
    }
}

// Empty when proc0 serves, so that LTO folds the park's call away.
const SCMI_PROC0: &str = r#"
/// What a parked core does for SCMI besides IRQ57 (rp1-rt): nothing when proc0 serves.
#[doc(hidden)]
#[unsafe(no_mangle)]
unsafe fn __rp1_scmi_park() {}
#[doc(hidden)]
pub trait __Proc1Entry {}
"#;

// The handlers are never inlined into a caller: a lab fixture that wraps a vector calls them.
const SCMI_PROC1: &str = r#"
/// What a parked core does for SCMI besides IRQ57 (rp1-rt).
#[doc(hidden)]
#[unsafe(no_mangle)]
unsafe fn __rp1_scmi_park() {
    if ::rp1_rt::status::__core() != 0 {
        // proc1 keeps its server's line serving.
        unsafe { ::rp1_rt::interrupt::__keep_scmi_on_park(::rp1_rt::pac::Interrupt::IO_BANK1 as u8) }
    } else {
        // proc0 tells a waiting proc1 that this epoch's start will not finish.
        unsafe { ::rp1_hal::scmi::__vector::proc0_parked() }
    }
}

#[unsafe(export_name = "__rp1_scmi_relay")]
#[::rp1_rt::resident(isram)]
unsafe extern "C" fn relay_handler() {
    unsafe { ::rp1_hal::scmi::__vector::proc0_relay() }
}

#[unsafe(export_name = "__rp1_scmi_proc1_server")]
#[::rp1_rt::resident]
#[inline(never)]
unsafe extern "C" fn io_bank1_handler() {
    unsafe { ::rp1_hal::scmi::__vector::proc1_server() }
}

/// `#[entry(proc1)]` implements it: proc1's SCMI server starts in its generated resources.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "services.scmi core = \"proc1\" needs #[entry(proc1)]: proc1's SCMI server starts before its main"
)]
pub trait __Proc1Entry {}
const _: () = {
    fn check<T: __Proc1Entry>() {}
    let _ = check::<Proc1Resources>;
};
"#;

/// The SCMI vectors of the declared serving core. rp1-hal names proc0's IRQ57 handler, the
/// server, `__rp1_p0_PROC_MISC`, as before the declaration existed, so the default images keep
/// its code. When proc1 serves, these assignments bind IRQ57 to the generated relay (resident
/// ISRAM) and proc1's IO_BANK1 line to proc1's server; a linker-script assignment takes
/// precedence over the object's definition, and the unreferenced server is not linked.
/// `cargo rp1 check` checks the result against the NOTE's PLATFORM record.
fn scmi_vectors(d: &metadata::Declaration) -> Result<String> {
    if d.scmi_core() != 1 {
        return Ok(String::new());
    }
    let mut vectors = String::from(
        r#"/* services.scmi core = "proc1": proc0's IRQ57 relays, proc1's IO_BANK1 serves. */
__rp1_p0_PROC_MISC = __rp1_scmi_relay;
__rp1_p1_IO_BANK1 = __rp1_scmi_proc1_server;
"#,
    );
    for (core, alarm) in scmi_wait_alarms(d)?.into_iter().enumerate() {
        let dispatcher = board::scmi_wait_dispatcher(core, alarm);
        writeln!(vectors, "__rp1_p{core}_TIMER_{alarm} = {dispatcher};")?;
    }
    Ok(vectors)
}

fn wait_alarm(core: &metadata::Core) -> Option<u8> {
    core.wait_timer.map(metadata::Alarm::number)
}

fn scmi_wait_alarms(d: &metadata::Declaration) -> Result<[u8; 2]> {
    let alarm = |core: &metadata::Core| -> Result<u8> {
        wait_alarm(core).ok_or_else(|| "missing SCMI wait timer".into())
    };
    Ok([alarm(&d.proc0)?, alarm(&d.proc1)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lab_record_follows_the_package_even_with_an_external_declaration() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("Cargo.toml"), "[workspace]").unwrap();
        for dir in ["lab/probe", "product", "target/out"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (package, declaration, lab) in [
            ("lab/probe", "target/out/baseline.toml", true),
            ("product", "lab/probe/alternate.toml", false),
        ] {
            let manifest = root.join(package).join("Cargo.toml");
            fs::write(&manifest, "[package]").unwrap();
            let path = root.join(declaration);
            fs::write(
                &path,
                "[package]\nname='probe'\nversion='0.1.0'\n[package.metadata.rp1]",
            )
            .unwrap();
            let (name, version, d) = load_declaration(&path, &manifest, |_| false).unwrap();
            let bytes = wire::descriptor(&name, &version, &d, [0; 32], [0; 20]).unwrap();
            assert_eq!(
                rp1_proto::note::Note::parse(&bytes)
                    .unwrap()
                    .lab()
                    .is_some(),
                lab
            );
        }
    }

    fn irq_fields(source: &str, core: usize) -> &str {
        source
            .split(&format!("pub struct Proc{core}Irq {{\n"))
            .nth(1)
            .unwrap()
            .split_once('\n')
            .unwrap()
            .1
            .split('}')
            .next()
            .unwrap()
    }

    #[test]
    fn irq_resources_follow_instance_and_alarm_ownership() {
        let cases = [
            ("uart0={tx=14,rx=15}", Some(("UART0", 25))),
            ("uart1={tx=0,rx=1}", Some(("UART1", 42))),
            ("uart2={tx=4,rx=5}", Some(("UART2", 43))),
            ("uart3={tx=8,rx=9}", Some(("UART3", 44))),
            ("uart4={tx=12,rx=13}", Some(("UART4", 45))),
            ("i2c0={sda=0,scl=1}", Some(("I2C0", 7))),
            ("i2c1={sda=2,scl=3}", Some(("I2C1", 8))),
            ("i2c2={sda=4,scl=5}", Some(("I2C2", 9))),
            ("i2c3={sda=6,scl=7}", Some(("I2C3", 10))),
            ("spi0={sck=11,mosi=10,miso=9}", Some(("SPI0", 19))),
            ("spi1={sck=21,mosi=20,miso=19}", Some(("SPI1", 20))),
            ("spi3={sck=7,mosi=6,miso=5}", Some(("SPI3", 22))),
            ("pwm0={}", Some(("PWM0", 5))),
            ("pwm1={}", Some(("PWM1", 41))),
            ("adc={}", Some(("ADC_FIFO", 52))),
            ("dma={}", None),
        ];
        for (declaration, expected) in cases {
            for core in 0..2 {
                let d: metadata::Declaration =
                    toml::from_str(&format!("[linux]\nkeep={{}}\n[proc{core}]\n{declaration}"))
                        .unwrap();
                d.validate().unwrap();
                let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
                if let Some((name, irq)) = expected {
                    let (kind, id) = metadata::peripheral_id(
                        &declaration.split_once('=').unwrap().0.to_ascii_uppercase(),
                    )
                    .unwrap();
                    assert_eq!(kind, rp1_proto::note::ownership_kind::BLOCK);
                    assert_eq!(
                        irq_fields(&source, core),
                        format!("pub {name}: proc{core}_irq::{name},\n")
                    );
                    assert!(source.contains(&format!(
                        "pub type {name} = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::BlockIrq<{id}>, {irq}, {core}>;"
                    )));
                } else {
                    assert_eq!(irq_fields(&source, core), "");
                }
                assert_eq!(irq_fields(&source, 1 - core), "");
            }
        }
        for core in 0..2 {
            for alarm in 0..4 {
                let d: metadata::Declaration =
                    toml::from_str(&format!("[proc{core}]\ntimer=['ALARM{alarm}']")).unwrap();
                d.validate().unwrap();
                let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
                assert_eq!(
                    irq_fields(&source, core),
                    format!("pub TIMER_{alarm}: proc{core}_irq::TIMER_{alarm},\n")
                );
                assert!(source.contains(&format!(
                    "pub type TIMER_{alarm} = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::AlarmIrq<{alarm}>, {}, {core}>;",
                    board::alarm_irq(core, alarm).unwrap()
                )));
                assert_eq!(irq_fields(&source, 1 - core), "");
            }
        }
    }

    #[test]
    fn wait_timer_keeps_alarm_ownership_but_reserves_its_handler() {
        let d: metadata::Declaration = toml::from_str("[proc1]\nwait_timer='ALARM2'").unwrap();
        let raw: metadata::Declaration = toml::from_str("[proc1]\ntimer=['ALARM2']").unwrap();
        let generated = generate("wait", "0.1", &d, [0; 32], [0; 20]).unwrap();
        let raw = generate("wait", "0.1", &raw, [0; 32], [0; 20]).unwrap();
        assert_eq!(generated.note, raw.note);
        assert_eq!(generated.dts, raw.dts);
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains("export_name = \"__rp1_p1_TIMER_2\""));
        assert!(source.contains("WaitTimer::__bind::<2, 28, 1>"));
        assert!(source.contains("pub wait_timer: ::rp1_hal::timer::WaitTimer"));
        assert!(!source.contains("pub TIMER_ALARM2:"));
        assert!(!source.contains("pub TIMER_2:"));
        // All vectors have declaration markers. The wait vector
        // has neither a public binding nor permission for a user handler.
        assert!(!source.contains("pub type TIMER_2 ="));
        assert!(!source.contains("impl sealed::Admitted for TIMER_2"));

        for declaration in [
            "[proc0]\nwait_timer='ALARM2'\ntimer=['ALARM2']",
            "[proc0]\nwait_timer='ALARM2'\n[proc1]\ntimer=['ALARM2']",
            "[proc0]\nwait_timer='ALARM3'\n[proc1]\nhost_irq=true",
        ] {
            let d: metadata::Declaration = toml::from_str(declaration).unwrap();
            assert!(d.validate().is_err(), "{declaration}");
        }
        // A non-canonical alarm name is refused when the declaration is read.
        let e = toml::from_str::<metadata::Declaration>("[proc0]\nwait_timer='ALARM02'")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("E0: proc0.wait_timer: unknown variant `ALARM02`"),
            "{e}"
        );
    }

    /// The alarm and SysTick assignment of design §4.6: every row is a build error.
    #[test]
    fn alarm_and_systick_assignment_errors() {
        for (declaration, error) in [
            // One owner per alarm, across cores and roles.
            (
                "[proc0]\ntimer=['ALARM1']\nperiodic='ALARM1'",
                "E3: TIMER.ALARM1 is declared by both proc0 and proc0",
            ),
            (
                "[proc0]\nperiodic='ALARM0'\n[proc1]\nwait_timer='ALARM0'",
                "E3: TIMER.ALARM0 is declared by both proc0 and proc1",
            ),
            (
                "[proc0]\nperiodic='ALARM2'\n[proc1]\nperiodic='ALARM2'",
                "E3: TIMER.ALARM2 is declared by both proc0 and proc1",
            ),
            // The period on the wait alarm is spelled as such, never as a second claim.
            (
                "[proc1]\nwait_timer='ALARM2'\nperiodic='ALARM2'",
                "E3: proc1.periodic and proc1.wait_timer both name TIMER.ALARM2",
            ),
            (
                "[proc1]\nperiodic='wait_timer'",
                "E5: proc1.periodic = \"wait_timer\" needs proc1.wait_timer",
            ),
            // ALARM3's interrupt is the host interrupt's vector.
            (
                "[proc0]\nhost_irq=true\n[proc1]\nperiodic='ALARM3'",
                "E3: TIMER.ALARM3 is declared by proc1 but proc0.host_irq owns it",
            ),
            (
                "[proc0]\nperiodic='ALARM4'",
                "E0: proc0.periodic: unknown variant `ALARM4`, expected one of `wait_timer`, `ALARM0`, `ALARM1`, `ALARM2`, `ALARM3`",
            ),
            (
                "[proc0]\nperiodic='alarm1'",
                "E0: proc0.periodic: unknown variant `alarm1`",
            ),
            (
                "[proc0]\nperiodic={ ALARM1 = {} }",
                "E0: proc0.periodic: invalid type: map, expected a string",
            ),
            (
                "[proc1]\ntimer=['ALARM1', 'ALARM9']",
                "E0: proc1.timer: unknown variant `ALARM9`, expected one of `ALARM0`, `ALARM1`, `ALARM2`, `ALARM3`",
            ),
            (
                "[proc1]\nwait_timer=2",
                "E0: proc1.wait_timer: invalid type: integer `2`, expected a string",
            ),
            ("[proc0]\nperiodic=1", "E0: proc0.periodic"),
            ("[proc0]\nsystick='yes'", "E0: proc0.systick"),
        ] {
            let message = toml::from_str::<metadata::Declaration>(declaration)
                .map_err(|e| e.to_string())
                .and_then(|d| d.validate().map_err(|e| e.to_string()))
                .expect_err(declaration);
            assert!(message.contains(error), "{declaration}: {message}");
        }
    }

    #[test]
    fn periodic_alarm_and_systick_are_generated_for_their_core() {
        for core in 0..2 {
            let other = 1 - core;
            let d: metadata::Declaration = toml::from_str(&format!(
                "[proc{core}]\nwait_timer='ALARM0'\nperiodic='ALARM2'\nsystick=true"
            ))
            .unwrap();
            let generated = generate("assign", "0.1", &d, [0; 32], [0; 20]).unwrap();
            let raw: metadata::Declaration = toml::from_str(&format!(
                "[proc{core}]\nwait_timer='ALARM0'\ntimer=['ALARM2']"
            ))
            .unwrap();
            // The dedicated alarm is owned like any declared alarm; SysTick is core-local.
            assert_eq!(
                generated.note,
                generate("assign", "0.1", &raw, [0; 32], [0; 20])
                    .unwrap()
                    .note
            );
            let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
            assert!(source.contains("pub periodic: ::rp1_hal::timer::Alarm<2>,"));
            assert!(source.contains(&format!(
                "pub systick: ::rp1_hal::systick::SysTick<{core}>,"
            )));
            // The application handles the dedicated alarm's and SysTick's interrupts.
            assert!(irq_fields(&source, core).contains("pub TIMER_2:"));
            let module = |c: usize| {
                let start = source.find(&format!("pub mod __irq_proc{c} {{")).unwrap();
                &source[start..start + source[start..].find("\n}\n").unwrap()]
            };
            assert!(module(core).contains("impl sealed::Admitted for TIMER_2 {}"));
            assert!(module(core).contains("impl sealed::Admitted for SysTick {}"));
            assert!(!module(other).contains("impl sealed::Admitted for SysTick {}"));
            assert!(generated.layout.contains(&format!(
                "ASSERT(__rp1_p{core}_SysTick != __rp1_default, \"proc{core}.systick needs #[interrupt(proc{core})] fn SysTick()\");"
            )));
            assert!(generated.layout.contains(&format!(
                "ASSERT(__rp1_p{core}_TIMER_2 != __rp1_default_irq,"
            )));
            assert!(
                !generated
                    .layout
                    .contains(&format!("ASSERT(__rp1_p{other}_TIMER_2"))
            );
            assert!(
                !generate("assign", "0.1", &raw, [0; 32], [0; 20])
                    .unwrap()
                    .layout
                    .contains(&format!("ASSERT(__rp1_p{core}_TIMER_2"))
            );
            assert!(
                !generated
                    .layout
                    .contains(&format!("ASSERT(__rp1_p{other}_SysTick"))
            );

            // On the wait alarm the period takes nothing more: no resource, no claim.
            let d: metadata::Declaration = toml::from_str(&format!(
                "[proc{core}]\nwait_timer='ALARM0'\nperiodic='wait_timer'"
            ))
            .unwrap();
            d.validate().unwrap();
            assert!(
                !generate("assign", "0.1", &d, [0; 32], [0; 20])
                    .unwrap()
                    .layout
                    .contains(&format!("ASSERT(__rp1_p{core}_TIMER_0"))
            );
            let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
            assert!(!source.contains("pub periodic:"));
            assert!(!source.contains("pub systick:"));
            assert!(!source.contains("impl sealed::Admitted for SysTick"));
        }
    }

    #[test]
    fn serial_wait_handlers_follow_instance_and_core() {
        for (module, alias, n, block, irq, pins) in [
            ("uart", "Uart", 0, 0, 25, "tx=14,rx=15"),
            ("uart", "Uart", 1, 1, 42, "tx=0,rx=1"),
            ("uart", "Uart", 2, 2, 43, "tx=4,rx=5"),
            ("uart", "Uart", 3, 3, 44, "tx=8,rx=9"),
            ("uart", "Uart", 4, 4, 45, "tx=12,rx=13"),
            ("spi", "Spi", 0, 16, 19, "sck=11,mosi=10,miso=9"),
            ("spi", "Spi", 1, 17, 20, "sck=21,mosi=20,miso=19"),
            ("spi", "Spi", 2, 18, 21, "sck=3,mosi=2,miso=1"),
            ("spi", "Spi", 3, 19, 22, "sck=7,mosi=6,miso=5"),
            ("spi", "Spi", 5, 21, 24, "sck=15,mosi=14,miso=13"),
            ("i2c", "I2c", 0, 32, 7, "sda=8,scl=9"),
            ("i2c", "I2c", 1, 33, 8, "sda=2,scl=3"),
            ("i2c", "I2c", 2, 34, 9, "sda=4,scl=5"),
            ("i2c", "I2c", 3, 35, 10, "sda=22,scl=23"),
        ] {
            let instance = format!("{module}{n}");
            let alias = format!("{alias}{n}");
            let vector = instance.to_ascii_uppercase();
            for core in 0..2 {
                let config = format!("[linux]\nkeep={{}}\n[proc{core}]\n{instance}={{{pins}}}");
                let timer = format!("{config}\nwait_timer='ALARM1'");
                let other_timer = format!("{config}\n[proc{}]\nwait_timer='ALARM1'", 1 - core);
                let custom = format!("{timer}\ncustom_{instance}_handler=true");
                let symbol = format!("__rp1_p{core}_{vector}");
                let mut artifacts = None;
                for (input, managed, custom) in [
                    (&timer, true, false),
                    (&config, false, false),
                    (&other_timer, false, false),
                    (&custom, false, true),
                ] {
                    let decl: metadata::Declaration = toml::from_str(input).unwrap();
                    decl.validate().unwrap();
                    let source = resources(&decl, &[], &decl.shm_layout().unwrap()).unwrap();
                    if instance == "uart0" {
                        assert_eq!(source.contains("pub type Uart0Parts"), managed);
                        assert!(!source.contains("mod log"));
                    }
                    for pattern in [
                        format!("export_name = \"{symbol}\""),
                        format!(".isram.text.{symbol}"),
                        format!("{module}::__on_interrupt::<{n}, {core}>()"),
                        format!(
                            "{alias}Parts = ::rp1_hal::{module}::Parts<{n}, {alias}Pins, ::rp1_hal::{module}::Irq<{n}, {core}>>"
                        ),
                        format!(
                            "Binding::<::rp1_rt::interrupt::BlockIrq<{block}>, {irq}, {core}>::new()"
                        ),
                    ] {
                        assert_eq!(source.contains(&pattern), managed, "{pattern}");
                    }
                    assert_eq!(
                        irq_fields(&source, core)
                            .contains(&format!("pub {vector}: proc{core}_irq::{vector},")),
                        !managed
                    );
                    assert_eq!(
                        source.contains(&format!("impl sealed::Admitted for {vector}")),
                        !managed
                    );
                    assert_eq!(
                        custom_irq_assertions(&decl)
                            .unwrap()
                            .contains(&format!("{symbol} != __rp1_default_irq")),
                        custom
                    );
                    if managed || custom {
                        let generated =
                            super::generate("serial", "0.1", &decl, [0; 32], [0; 20]).unwrap();
                        if let Some((note, dts)) = artifacts.take() {
                            assert_eq!(generated.note, note);
                            assert_eq!(generated.dts, dts);
                        } else {
                            artifacts = Some((generated.note, generated.dts));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dma_irq_requires_one_owner_and_can_be_disabled() {
        let declare = |input: &str| -> Result<String> {
            let decl: metadata::Declaration = toml::from_str(input)?;
            decl.validate()?;
            resources(&decl, &[], &decl.shm_layout()?)
        };
        let split = "[proc0]\nwait_timer='ALARM0'\ndma={channels=[0]}\n\
                     [proc1]\nwait_timer='ALARM1'\ndma={channels=[7]}";
        assert!(
            declare(split)
                .unwrap_err()
                .to_string()
                .contains("proc0 and proc1 both enable shared DMA IRQ40")
        );
        assert!(
            declare(&split.replace("channels=[7]", "channels=[7],irq=true"))
                .unwrap_err()
                .to_string()
                .contains("proc0 and proc1 both enable shared DMA IRQ40")
        );
        assert!(
            declare(&split.replace("wait_timer='ALARM1'\ndma={", "dma={irq=true,"))
                .unwrap_err()
                .to_string()
                .contains("proc1 DMA IRQ requires")
        );
        for core in 0..2 {
            let input = format!("[proc{core}]\nwait_timer='ALARM1'\ndma={{}}");
            let source = declare(&input).unwrap();
            assert!(source.contains(&format!("pub type DmaMode = ::rp1_hal::dma::Irq<{core}>;")));
            assert!(source.contains("::rp1_hal::dma::Token::new(::rp1_hal::dma::Irq::__bind("));
            assert!(!source.contains("pub dma_irq:"));
            assert!(source.contains(&format!("__rp1_p{core}_DMA")));
            assert!(!source.contains(&format!("__rp1_p{}_DMA", 1 - core)));
            assert!(!source.contains("impl sealed::Admitted for DMA"));
            assert_eq!(irq_fields(&source, core), "");
            let peer_channel = [7, 0][core];
            let error = declare(&split.replace(
                &format!("channels=[{peer_channel}]"),
                &format!("channels=[{peer_channel}],irq=false"),
            ))
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("DMA is declared by both proc0 and proc1")
            );

            for polling in [
                format!("[proc{core}]\ndma={{}}"),
                input.replace("dma={}", "dma={irq=false}"),
            ] {
                let source = declare(&polling).unwrap();
                assert!(!source.contains("pub dma_irq:"));
                assert!(!source.contains(&format!("__rp1_p{core}_DMA")));
                assert!(source.contains(&format!(
                    "pub type DmaMode = ::rp1_hal::dma::Polled<{core}>;"
                )));
                assert!(source.contains("pub ch0: DmaChannel<0>,"));
            }
            assert!(declare(&format!("[proc{core}]\ndma={{irq=true}}")).is_err());
        }
    }

    #[test]
    fn unverified_irqs_stay_unexposed_with_a_wait_timer() {
        for core in 0..2 {
            let input = format!("[proc{core}]\nwait_timer='ALARM1'");
            for (n, reason) in [
                (4, "is slave-only"),
                (6, "has no bank-0 pins"),
                (7, "is slave-only"),
                (8, "has no bank-0 pins"),
            ] {
                let candidate = format!("{input}\nspi{n}={{sck=3,mosi=2,miso=1}}");
                let error = toml::from_str::<metadata::Declaration>(&candidate).unwrap_err();
                assert!(
                    error.message().contains(&format!("SPI{n} {reason}")),
                    "{error}"
                );
                assert!(board::irq_routes().all(|line| line.name != format!("SPI{n}")));
            }
        }
    }

    #[test]
    fn adc_fifo_wait_handler_uses_the_verified_line_and_same_core_timer() {
        for core in 0..2 {
            let adc = format!("[proc{core}]\nadc={{}}");
            let managed = format!("{adc}\nwait_timer='ALARM1'");
            let other_core = format!("{adc}\n[proc{}]\nwait_timer='ALARM1'", 1 - core);
            let custom = format!("{managed}\ncustom_adc_handler=true");
            let render = |manifest: &str| {
                let d: metadata::Declaration = toml::from_str(manifest).unwrap();
                d.validate().unwrap();
                (
                    resources(&d, &[], &d.shm_layout().unwrap()).unwrap(),
                    custom_irq_assertions(&d).unwrap(),
                )
            };

            let (source, _) = render(&managed);
            let symbol = format!("__rp1_p{core}_ADC_FIFO");
            let block = rp1_proto::BlockId::Adc as u16;
            assert!(source.contains(&format!(".isram.text.{symbol}")));
            assert!(source.contains(&format!("adc::__on_interrupt::<0, {core}>()")));
            assert!(source.contains(&format!(
                "AdcParts = ::rp1_hal::adc::Parts<::rp1_hal::adc::Irq<0, {core}>>"
            )));
            assert!(source.contains(&format!(
                "Binding::<::rp1_rt::interrupt::BlockIrq<{block}>, 52, {core}>::new()"
            )));
            assert!(!source.contains("impl sealed::Admitted for ADC_FIFO"));
            assert!(!irq_fields(&source, core).contains("pub ADC_FIFO"));

            for (input, expects_assertion) in [(&adc, false), (&other_core, false), (&custom, true)]
            {
                let (raw, checks) = render(input);
                assert!(!raw.contains(&symbol));
                assert!(!raw.contains("AdcParts"));
                assert!(raw.contains("impl sealed::Admitted for ADC_FIFO"));
                assert!(
                    irq_fields(&raw, core)
                        .contains(&format!("pub ADC_FIFO: proc{core}_irq::ADC_FIFO,"))
                );
                assert_eq!(
                    checks.contains(&format!("{symbol} != __rp1_default_irq")),
                    expects_assertion
                );
            }
        }
    }

    #[test]
    fn pio_wait_generation_obeys_the_route_and_alarm() {
        let declaration = |core: usize, timer: &str| {
            let input = format!("[proc{core}]\npio={{sms=[0,3]}}\n{timer}");
            toml::from_str::<metadata::Declaration>(&input).unwrap()
        };
        let render = |d: &metadata::Declaration| {
            d.validate().unwrap();
            resources(d, &[], &d.shm_layout().unwrap()).unwrap()
        };

        let published: Vec<_> = board::irq_routes()
            .filter(|line| {
                matches!(
                    line.owner,
                    board::IrqOwner::Instance(rp1_proto::BlockId::Pio)
                )
            })
            .collect();
        assert_eq!(
            published
                .iter()
                .map(|line| (line.name, line.irq))
                .collect::<Vec<_>>(),
            [("PIO_0", 50), ("PIO_1", 51)],
        );
        let mask = published.iter().fold(0, |mask, line| {
            mask | (1 << (line.irq - rp1_proto::board::PIO_IRQ0 as u8))
        });
        for core in 0..2 {
            let managed = render(&declaration(core, "wait_timer='ALARM0'"));
            let no_alarm = render(&declaration(core, ""));
            let alarm_elsewhere = render(&declaration(
                core,
                &format!("[proc{}]\nwait_timer='ALARM0'", 1 - core),
            ));
            let custom = declaration(core, "wait_timer='ALARM0'\ncustom_pio_handler=true");
            let custom_source = render(&custom);
            let custom_checks = custom_irq_assertions(&custom).unwrap();
            assert!(no_alarm.contains("pub sm3: ::rp1_hal::pio::UninitStateMachine<3>,"));
            for source in [&no_alarm, &alarm_elsewhere, &custom_source] {
                assert!(!source.contains("::rp1_hal::pio::Irq<"));
                assert!(!source.contains("::rp1_hal::pio::__bind_irq"));
            }
            for line in &published {
                let vector = line.name;
                let number = line.irq - rp1_proto::board::PIO_IRQ0 as u8;
                let symbol = format!("__rp1_p{core}_{vector}");
                assert!(managed.contains(&symbol));
                assert!(managed.contains(&format!("pio::__on_interrupt::<{number}, {core}>")));
                assert!(managed.contains(&format!("pio::Irq<{core}, {mask}>")));
                assert!(!managed.contains(&format!("impl sealed::Admitted for {vector}")));
                assert!(!irq_fields(&managed, core).contains(&format!("pub {vector}")));
                for source in [&no_alarm, &alarm_elsewhere, &custom_source] {
                    assert!(irq_fields(source, core).contains(&format!("pub {vector}")));
                    assert!(!source.contains(&symbol));
                }
                assert!(custom_checks.contains(&format!("{symbol} != __rp1_default_irq")));
            }
        }
    }

    #[test]
    fn gpio_irq_resources_are_separate_from_pin_state_and_core_local() {
        let d: metadata::Declaration = toml::from_str(
            "[proc0]\ngpio=[22]\ngpio_irq=[22]\n[proc1]\ngpio=[26,27]\ngpio_irq=[26,27]",
        )
        .unwrap();
        d.validate().unwrap();
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        for (core, pins) in [(0, &[22][..]), (1, &[26, 27][..])] {
            let mut expected = format!("pub IO_BANK0: proc{core}_irq::IO_BANK0,\n");
            for pin in pins {
                expected.push_str(&format!(
                    "pub gpio{pin}: ::rp1_hal::gpio::PinIrq<{pin}, {core}>,\n"
                ));
                assert!(source.contains(&format!("pub gpio{pin}: ::rp1_hal::gpio::Pin<{pin}>,")));
                assert!(source.contains(&format!(
                    "gpio{pin}: unsafe {{ ::rp1_hal::gpio::PinIrq::new() }},"
                )));
            }
            assert_eq!(irq_fields(&source, core), expected);
        }
    }

    #[test]
    fn doorbell_adds_one_bank_line_and_no_pin_resource() {
        let d: metadata::Declaration =
            toml::from_str("[proc1]\ngpio=[22]\ngpio_irq=[22]\ndoorbell=27").unwrap();
        d.validate().unwrap();
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert_eq!(
            irq_fields(&source, 1),
            "pub IO_BANK0: proc1_irq::IO_BANK0,\n\
             pub gpio22: ::rp1_hal::gpio::PinIrq<22, 1>,\n"
        );
        assert!(!source.contains("gpio27"), "{source}");
        let d: metadata::Declaration = toml::from_str("[proc0]\ndoorbell=26").unwrap();
        d.validate().unwrap();
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert_eq!(
            irq_fields(&source, 0),
            "pub IO_BANK0: proc0_irq::IO_BANK0,\n"
        );
        assert!(!source.contains("gpio26"), "{source}");
    }

    #[test]
    fn instances_are_handed_out_as_typed_parts_and_pins_keep_only_the_rest() {
        let d: metadata::Declaration = toml::from_str(
            r#"
[proc0]
gpio = [6, 22]
timer = ["ALARM0"]
i2c1 = { sda = 2, scl = 3 }
uart2 = { tx = 4, rx = 5 }
[proc1]
gpio = [8, 27]
adc = {}
spi0 = { sck = 11, mosi = 10, miso = 9 }
"#,
        )
        .unwrap();
        d.validate().unwrap();
        let s = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        for field in [
            "pub TIMER_ALARM0: ::rp1_hal::timer::Alarm<0>,",
            "pub type I2c1Pins = (::rp1_hal::gpio::Pin<2>, ::rp1_hal::gpio::Pin<3>);",
            "pub type Uart2Pins = (::rp1_hal::gpio::Pin<4>, ::rp1_hal::gpio::Pin<5>);",
            "pub type Spi0Pins = (::rp1_hal::gpio::Pin<11>, ::rp1_hal::gpio::Pin<10>, ::rp1_hal::gpio::Pin<9>);",
            "pub type I2c1 = ::rp1_hal::i2c::I2c<1, I2c1Pins>;",
            "pub type Uart2 = ::rp1_hal::uart::Uart<2, Uart2Pins>;",
            "pub type Spi0 = ::rp1_hal::spi::Spi<0, Spi0Pins>;",
            "pub i2c1: ::rp1_hal::i2c::Parts<1, I2c1Pins>,",
            "pub uart2: ::rp1_hal::uart::Parts<2, Uart2Pins>,",
            "pub adc: ::rp1_hal::adc::Token,",
            "pub spi0: ::rp1_hal::spi::Parts<0, Spi0Pins>,",
            "uart2: ::rp1_hal::uart::Parts::new(unsafe { ::rp1_hal::uart::Token::new() }, \
             ::rp1_hal::uart::Pins::<2>::builder().tx(unsafe { ::rp1_hal::gpio::Pin::new() }).rx(unsafe { ::rp1_hal::gpio::Pin::new() })),",
        ] {
            assert!(s.contains(field), "{field}\n{s}");
        }
        let pins = |core: &str| -> Vec<&str> {
            let start = s.find(&format!("pub struct {core}Pins {{")).unwrap();
            let body = &s[start..start + s[start..].find('}').unwrap()];
            body.lines()
                .skip(1)
                .filter(|line| line.starts_with("pub "))
                .collect()
        };
        // A GPIO next to the instance's pins stays a plain pin.
        assert_eq!(
            pins("Proc0"),
            [
                "pub gpio6: ::rp1_hal::gpio::Pin<6>,",
                "pub gpio22: ::rp1_hal::gpio::Pin<22>,"
            ]
        );
        assert_eq!(
            pins("Proc1"),
            [
                "pub gpio8: ::rp1_hal::gpio::Pin<8>,",
                "pub gpio27: ::rp1_hal::gpio::Pin<27>,"
            ]
        );
    }
}

#[cfg(test)]
mod pwm_tests {
    use super::*;

    #[test]
    fn same_core_timer_reserves_pwm_reload_irq() {
        for (name, block, irq) in [("pwm0", 0, 5), ("pwm1", 1, 41)] {
            let vector = name.to_ascii_uppercase();
            for core in 0..2 {
                let owner = format!("[proc{core}]\n{name}={{}}");
                let timer = format!("wait_timer='ALARM{core}'");
                for (manifest, managed) in [
                    (format!("{owner}\n{timer}"), true),
                    (format!("{owner}\n[proc{}]\n{timer}", 1 - core), false),
                    (
                        format!("{owner}\n{timer}\ncustom_{name}_handler=true"),
                        false,
                    ),
                ] {
                    let d: metadata::Declaration = toml::from_str(&manifest).unwrap();
                    d.validate().unwrap();
                    let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
                    assert_eq!(
                        source
                            .contains(&format!("pwm::Token<{block}, ::rp1_hal::pwm::Irq<{core}>>")),
                        managed
                    );
                    assert_eq!(
                        source.contains(&format!("pwm::__on_interrupt::<{block}, {core}>")),
                        managed
                    );
                    assert_eq!(
                        source.contains(&format!("pub {vector}: proc{core}_irq::{vector},")),
                        !managed
                    );
                    assert_eq!(
                        board::irq_routes_for(core)
                            .find(|line| line.name == vector)
                            .unwrap()
                            .irq,
                        irq
                    );
                }
            }
        }
    }

    #[test]
    fn the_generated_platform_has_no_lab_hook() {
        let d: metadata::Declaration = toml::from_str("[proc0]\n").unwrap();
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains("pub fn prepare("));
        assert!(!source.contains("before_link"));
        assert!(!source.contains("test-hooks"));
    }

    #[test]
    fn resources_issue_block_tokens_and_retain_optional_pins() {
        let d =
            toml::from_str("[proc0]\npwm0={channel0=12,channel2=18}\n[proc1]\npwm1={}").unwrap();
        let s = super::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        for field in [
            "pub pwm0: ::rp1_hal::pwm::Token<0>",
            "pub pwm1: ::rp1_hal::pwm::Token<1>",
            "pub gpio12: ::rp1_hal::gpio::Pin<12>",
            "pub gpio18: ::rp1_hal::gpio::Pin<18>",
        ] {
            assert!(s.contains(field), "{field}");
        }
    }

    /// rp1-rt's terminal paths call `__rp1_log_end`: it gives up the logger's claim with a log,
    /// and it is empty without one.
    #[test]
    fn every_image_defines_the_log_end_hook() {
        for (declaration, hook) in [
            ("[proc0]\n", "unsafe fn __rp1_log_end(_core: u32) {}"),
            (
                "log = { sink = \"uart0\", baudrate = 115200 }\n[proc0]\n",
                "unsafe fn __rp1_log_end(core: u32) { unsafe { LOGGER.end_of_core(core) } }",
            ),
        ] {
            let d: metadata::Declaration = toml::from_str(declaration).unwrap();
            d.validate().unwrap();
            let s = super::resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
            assert_eq!(s.matches("fn __rp1_log_end(").count(), 1, "{declaration}");
            assert!(s.contains(hook), "{declaration}");
        }
    }
}
