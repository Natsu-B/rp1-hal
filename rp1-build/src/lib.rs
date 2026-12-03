//! Build-time declaration validation and reproducible static artifacts.
pub use rp1_dt::fdt;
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
    alarm: String,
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
        load_declaration(path, |feature| features.contains(&feature))?;
    declaration.validate()?;
    Ok((name, version, declaration))
}

fn load_declaration(
    path: &Path,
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
        let ConditionalWaitTimer { alarm, feature } = wait_timer.clone().try_into()?;
        if !m.features.contains_key(&feature) {
            return Err(
                format!("E0: {owner}.wait_timer: unknown Cargo feature '{feature}'").into(),
            );
        }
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
    let d: metadata::Declaration = m.package.metadata.rp1.try_into()?;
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
        declaration.link_wake = metadata::LinkWakeProfile::DeliveryFixture;
    })
}

/// Configure a lab image that maps the link window before Ready through
/// `rp1::link::__map_for_probe`. The firmware enables `rp1-link/test-hooks`.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __configure_with_probe(types: &[(&str, metadata::TypeInfo)]) -> Result<()> {
    configure_manifest(Path::new("Cargo.toml"), types, |declaration| {
        declaration.map_probe = true;
    })
}

/// Generate the lab-only IRQ40 route through the fixture crate’s observe_irq hook.
#[cfg(feature = "internal-dma-irq-fixture")]
#[doc(hidden)]
pub fn __configure_dma_irq_fixture(
    path: &Path,
    core: u8,
    types: &[(&str, metadata::TypeInfo)],
) -> Result<()> {
    configure_manifest(path, types, |declaration| {
        declaration.dma_irq_fixture = Some(core);
    })
}

fn configure_manifest(
    path: &Path,
    types: &[(&str, metadata::TypeInfo)],
    setup: impl FnOnce(&mut metadata::Declaration),
) -> Result<()> {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let path = manifest_dir.join(path);
    let (name, version, mut d) = load_declaration(&path, |feature| {
        // Cargo supplies one CARGO_FEATURE_<NAME> to this build script per active feature.
        let key = format!("CARGO_FEATURE_{}", feature.to_uppercase().replace('-', "_"));
        env::var_os(key).is_some()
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
    println!("cargo:rustc-check-cfg=cfg(feature, values(\"test-hooks\"))");
    println!("cargo:rerun-if-changed={}", path.display());
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("../../rp1-rt/link.x").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("../../rp1-pac/irq.x").display()
    );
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
    let status_end = if d.has_link_wake() {
        rp1_proto::wake::mailbox::END
    } else {
        rp1_proto::status::END
    };
    let layout = format!(
        "__stack_size0 = {};\n__stack_size1 = {};\n__stack_margin0 = {};\n__stack_margin1 = {};\n{}\n\
         __rp1_status_clear_end = ORIGIN(LINK) + {status_end:#x};\n{}{}",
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
            let n = alarm.strip_prefix("ALARM").unwrap();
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
/// `cargo rp1 check` checks the result against the NOTE's SERVICES record.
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

fn wait_alarm(core: &metadata::Core) -> Result<Option<u8>> {
    Ok(core
        .wait_timer
        .as_deref()
        .map(|alarm| alarm.strip_prefix("ALARM").unwrap().parse::<u8>())
        .transpose()?)
}

fn scmi_wait_alarms(d: &metadata::Declaration) -> Result<[u8; 2]> {
    let alarm = |core: &metadata::Core| -> Result<u8> {
        wait_alarm(core)?.ok_or_else(|| "missing SCMI wait timer".into())
    };
    Ok([alarm(&d.proc0)?, alarm(&d.proc1)?])
}

fn resources(
    d: &metadata::Declaration,
    note: &[u8],
    shm: &metadata::ShmLayout<'_>,
) -> Result<String> {
    let dma_fixture = driver_irq::dma_fixture(d)?;
    let dma_owner = dma_fixture.or(driver_irq::dma_irq_owner(d)?);
    let elf_note = wire::elf_note(note);
    let mut s = format!(
        "pub mod rp1 {{\n#[used] #[unsafe(link_section = \".note.rp1\")] static NOTE: [u8;{}] = {:?};\n#[used] #[unsafe(link_section = \".rp1.dtbo\")] static OVERLAY: [u8;include_bytes!(concat!(env!(\"OUT_DIR\"),\"/rp1-app.dtbo\")).len()] = *include_bytes!(concat!(env!(\"OUT_DIR\"),\"/rp1-app.dtbo\"));\n",
        elf_note.len(),
        elf_note
    );
    if let Some(core) = dma_fixture {
        let section = board::DMA_IRQ_FIXTURE_SECTION;
        writeln!(
            s,
            "#[used] #[unsafe(link_section = {section:?})] static DMA_IRQ_FIXTURE: [u8; 1] = [{core}];"
        )?;
    }
    let safety = d
        .safety
        .as_ref()
        .map(|safety| safety::generate(safety, d))
        .transpose()?;
    let wake = d.wake_config(shm);
    let irq_link = wake.is_some();
    if irq_link {
        s.push_str("const _: () = ::rp1_rt::status::__REQUIRES_LINK_WAKE;\n");
    }
    if irq_link || !shm.regions.is_empty() {
        s.push_str("pub mod link {\n");
        s.push_str(&link::generate(d, shm, note, wake)?);
        s.push_str("}\n");
    }
    for (index, c) in [&d.proc0, &d.proc1].into_iter().enumerate() {
        if let Some(pin) = c.doorbell {
            s.push_str(&format!(
                "/// proc{index}'s doorbell, which Linux rings (`doorbell = {pin}`).\n\
                 pub type Doorbell{index} = ::rp1_link::notify::Doorbell<{pin}, {index}>;\n"
            ));
            if irq_link
                && shm
                    .regions
                    .iter()
                    .any(|r| r.receives_doorbell(index as u8, d.credit_wake()))
            {
                writeln!(
                    s,
                    "pub type WakeDoorbell{index} = ::rp1_link::notify::TicketDoorbell<{pin}, {index}>;"
                )?;
            }
        }
    }
    for (index, c) in [&d.proc0, &d.proc1].into_iter().enumerate() {
        let ty = format!("Proc{index}Resources");
        let has_link = shm
            .regions
            .iter()
            .any(|r| usize::from(r.core()) == index + 1);
        let data_bell = !c.custom_doorbell_handler
            && shm
                .regions
                .iter()
                .any(|r| r.receives_doorbell(index as u8, d.credit_wake()));
        let startup_pin = d.startup_doorbell.filter(|_| index == 0 || c.host_irq);
        let owner_kick = index == 1 && startup_pin.is_some();
        let doorbell = data_bell || startup_pin.is_some();
        let user_bank0 = c.custom_doorbell_handler || !c.gpio_irq.is_empty();
        if doorbell {
            writeln!(
                s,
                "#[unsafe(export_name = \"__rp1_p{index}_IO_BANK0\")]\n\
                 #[unsafe(link_section = \".isram.text.__rp1_p{index}_IO_BANK0\")]\n\
                 unsafe extern \"C\" fn doorbell_proc{index}() {{"
            )?;
            if let Some(pin) = startup_pin {
                if owner_kick {
                    writeln!(
                        s,
                        "unsafe {{ ::rp1_link::notify::__startup_owner_irq::<{pin}>() }};"
                    )?;
                } else {
                    writeln!(
                        s,
                        "unsafe {{ ::rp1_link::notify::Doorbell::<{pin}, 0>::new() }}.ack_and_signal();"
                    )?;
                }
            }
            if c.doorbell.is_some() && !c.custom_doorbell_handler {
                writeln!(s, "unsafe {{ Doorbell{index}::new() }}.ack_and_signal();")?;
            }
            if user_bank0 {
                let mut pending = Vec::new();
                if !c.gpio_irq.is_empty() {
                    let mask = c.gpio_irq.iter().fold(0u32, |mask, pin| mask | (1 << pin));
                    pending.push(format!(
                        "unsafe {{ ::rp1_hal::gpio::__irq_pending::<{index}>({mask:#x}) }}"
                    ));
                }
                if c.custom_doorbell_handler {
                    pending.push(format!("unsafe {{ Doorbell{index}::new() }}.is_pending()"));
                }
                writeln!(
                    s,
                    "unsafe extern \"C\" {{ fn __rp1_p{index}_IO_BANK0_user(); }}\n\
                     if {} {{ unsafe {{ __rp1_p{index}_IO_BANK0_user() }}; }}",
                    pending.join(" || ")
                )?;
            }
            s.push_str("}\n");
        }
        let wait_alarm = wait_alarm(c)?;
        if let Some(alarm) = wait_alarm {
            let dispatcher = if d.scmi_core() == 1 {
                board::scmi_wait_dispatcher(index, alarm)
            } else {
                format!("__rp1_p{index}_TIMER_{alarm}")
            };
            writeln!(
                s,
                "#[unsafe(export_name = \"{dispatcher}\")]\n\
                #[unsafe(link_section = \".isram.text.__rp1_p{index}_TIMER_{alarm}\")]\n\
                unsafe extern \"C\" fn wait_timer_proc{index}() {{\n\
                    unsafe {{ ::rp1_hal::timer::WaitTimer::__on_interrupt::<{alarm}>() }};\n\
                }}"
            )?;
        }
        let mut managed = Vec::new();
        for irq in driver_irq::DRIVERS {
            if let Some(line) = irq.line(index)?
                && irq.is_managed(c)
            {
                managed.push((irq, line));
            }
        }
        for (irq, line) in &managed {
            let vector = line.name;
            let module = irq.module;
            let instance = irq.handler_stem(line);
            let n = irq.number(line)?;
            writeln!(
                s,
                "#[unsafe(export_name = \"__rp1_p{index}_{vector}\")]\n\
                #[unsafe(link_section = \".isram.text.__rp1_p{index}_{vector}\")]\n\
                unsafe extern \"C\" fn {instance}_wait_proc{index}() {{\n\
                    unsafe {{ ::rp1_hal::{module}::__on_interrupt::<{n}, {index}>() }};\n\
                }}"
            )?;
        }
        let dma_irq = dma_owner == Some(index);
        if dma_irq {
            let dispatch = format!("unsafe {{ ::rp1_hal::dma::Irq::<{index}>::__on_interrupt() }}");
            let handler = if dma_fixture == Some(index) {
                format!("crate::observe_irq(|| {dispatch});")
            } else {
                format!("{dispatch};")
            };
            s.push_str(&format!(
                "#[unsafe(export_name = \"__rp1_p{index}_DMA\")]\n\
                 #[unsafe(link_section = \".isram.text.__rp1_p{index}_DMA\")]\n\
                 unsafe extern \"C\" fn dma_wait_proc{index}() {{\n\
                     {handler}\n\
                 }}\n"
            ));
        }
        let dma_pool = c.instances.get("dma").and_then(|instance| match instance {
            metadata::Instance::Dma(dma) => dma.pool,
            _ => None,
        });
        if let Some(metadata::DmaPool { slots, bytes }) = dma_pool {
            writeln!(
                s,
                "#[repr(C, align(16))]\nstruct Proc{index}DmaMemory([[u8; {bytes}]; {slots}]);\n\
                 #[unsafe(link_section = \".shared\")]\n\
                 static mut PROC{index}_DMA_MEMORY: Proc{index}DmaMemory =\n\
                 Proc{index}DmaMemory([[0; {bytes}]; {slots}]);"
            )?;
        }
        // Instances come as bundles of their token and pins; `pins` keeps the rest.
        let parts = c
            .instances
            .iter()
            .map(|(name, instance)| match instance {
                metadata::Instance::Dma(channels) => dma_resource(
                    &mut s,
                    index,
                    channels.selected(),
                    c.instances.contains_key("pio"),
                    dma_irq,
                ),
                metadata::Instance::Pio(pio) => pio_resource(
                    &mut s,
                    index,
                    pio,
                    managed
                        .iter()
                        .copied()
                        .filter(|(irq, _)| irq.instance == name),
                ),
                _ => instance_resource(
                    &mut s,
                    name,
                    instance,
                    managed
                        .iter()
                        .find(|(irq, _)| irq.instance == name)
                        .map(|(_, line)| (*line, index)),
                ),
            })
            .collect::<Result<Vec<_>>>()?;
        // The doorbell pin's force bit belongs to the doorbell, not to a `Pin`.
        let pio_pins = c
            .instances
            .values()
            .find_map(|instance| match instance {
                metadata::Instance::Pio(pio) => Some(pio.pins.as_slice()),
                _ => None,
            })
            .unwrap_or_default();
        let pins: Vec<_> = c
            .pins()
            .into_iter()
            .filter(|p| Some(*p) != c.doorbell)
            .filter(|p| !parts.iter().any(|(_, _, used)| used.contains(p)))
            // The declared safety pins belong to `rp1::safety` (the owner's only).
            .filter(|p| {
                !safety
                    .as_ref()
                    .is_some_and(|safety| safety.pins.contains(p))
            })
            .map(|pin| {
                if pio_pins.contains(&pin) {
                    (pin, "pio::PioPin", "__new")
                } else {
                    (pin, "gpio::Pin", "new")
                }
            })
            .collect();
        s.push_str(&format!("pub struct Proc{index}Pins {{\n_private: ::core::marker::PhantomData<::core::cell::Cell<()>>,\n"));
        for (pin, ty, _) in &pins {
            writeln!(s, "pub gpio{pin}: ::rp1_hal::{ty}<{pin}>,")?;
        }
        let lines: Vec<_> = board::irq_routes_for(index)
            .filter(|line| line.irq != board::DMA_IRQ)
            .filter(|line| {
                !managed
                    .iter()
                    .any(|(_, managed_line)| managed_line.name == line.name)
            })
            .filter(|line| match line.owner {
                board::IrqOwner::GpioBank0 => {
                    !c.gpio_irq.is_empty() || c.doorbell.is_some() || startup_pin.is_some()
                }
                board::IrqOwner::Alarm(alarm) => {
                    let alarm = format!("ALARM{alarm}");
                    c.timer.contains(&alarm) || c.periodic_alarm() == Some(&alarm)
                }
                // By block, not name: the ADC's line is ADC_FIFO.
                board::IrqOwner::Instance(_) => c.instances.keys().any(|key| {
                    metadata::peripheral_id(&key.to_ascii_uppercase()).ok()
                        == Some(line.owner.ownership())
                }),
            })
            .collect();
        let undeclared = format!(
            "{{Self}} is not declared for proc{index}. Add a supported source to [package.metadata.rp1.proc{index}]"
        );
        let bank0_error = if doorbell {
            "IO_BANK0 has no application sources. Declare gpio_irq or set custom_doorbell_handler = true"
        } else {
            &undeclared
        };
        writeln!(
            s,
            "}}\n#[doc(hidden)]\n#[allow(non_camel_case_types)]\npub mod __irq_proc{index} {{\n\
             pub trait Handler {{}}\n\
             mod sealed {{ pub trait Admitted {{}} }}\n\
             #[diagnostic::on_unimplemented(message = {undeclared:?})]\n\
             pub trait Declared: sealed::Admitted {{}}\n\
             impl<T: sealed::Admitted> Declared for T {{}}\n\
             #[diagnostic::on_unimplemented(message = {bank0_error:?})]\n\
             pub trait Bank0Declared: sealed::Admitted {{}}\n\
             impl<T: sealed::Admitted> Bank0Declared for T {{}}"
        )?;
        for name in rp1_pac::INTERRUPT_NAMES {
            writeln!(s, "pub enum {name} {{}}")?;
        }
        // The core's SysTick exception, admitted by `systick = true`.
        s.push_str("pub enum SysTick {}\n");
        if c.systick {
            s.push_str("impl sealed::Admitted for SysTick {}\n");
        }
        for line in &lines {
            if !doorbell || line.irq != 0 || user_bank0 {
                writeln!(s, "impl sealed::Admitted for {} {{}}", line.name)?;
            }
        }
        writeln!(
            s,
            "}}\n/// Binding types for IRQ resources declared by proc{index}.\n\
             #[allow(non_camel_case_types)]\npub mod proc{index}_irq {{"
        )?;
        for line in &lines {
            let board::VerifiedIrq {
                name, irq, owner, ..
            } = line;
            let source = owner.source_type();
            let priority = match (doorbell && *irq == 0, user_bank0) {
                (true, true) => ", ::rp1_rt::interrupt::SharedDoorbell",
                (true, false) => ", ::rp1_rt::interrupt::FixedDoorbell",
                (false, _) => "",
            };
            writeln!(
                s,
                "pub type {name} = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::{source}, {irq}, {index}{priority}>;"
            )?;
        }
        writeln!(
            s,
            "}}\n#[allow(non_snake_case)]\npub struct Proc{index}Irq {{\n_private: ::core::marker::PhantomData<::core::cell::Cell<()>>,"
        )?;
        for line in &lines {
            let name = line.name;
            writeln!(s, "pub {name}: proc{index}_irq::{name},")?;
        }
        for pin in &c.gpio_irq {
            s.push_str(&format!(
                "pub gpio{pin}: ::rp1_hal::gpio::PinIrq<{pin}, {index}>,\n"
            ));
        }
        s.push_str("}\n#[allow(non_snake_case)]\n");
        s.push_str(&format!(
            "#[non_exhaustive]\npub struct {ty} {{ pub pins: Proc{index}Pins, pub irq: Proc{index}Irq,\n"
        ));
        for alarm in &c.timer {
            let p = format!("TIMER.{alarm}");
            s.push_str(&format!(
                "pub TIMER_{alarm}: {},\n",
                metadata::peripheral_type(&p)?
            ));
        }
        if wait_alarm.is_some() {
            s.push_str("pub wait_timer: ::rp1_hal::timer::WaitTimer,\n");
        }
        if let Some(alarm) = c.periodic_alarm() {
            let ty = metadata::peripheral_type(&format!("TIMER.{alarm}"))?;
            writeln!(s, "pub periodic: {ty},")?;
        }
        if c.systick {
            writeln!(s, "pub systick: ::rp1_hal::systick::SysTick<{index}>,")?;
        }
        if let Some(safety) = &safety {
            s.push_str(&safety.fields[index].0);
        }
        if dma_irq {
            writeln!(s, "pub dma_irq: ::rp1_hal::dma::Irq<{index}>,")?;
        }
        if let Some(pool) = dma_pool {
            writeln!(s, "pub dma_pool: ::rp1_hal::dma::Pool<{}>,", pool.slots)?;
        }
        for (name, (field_ty, _, _)) in c.instances.keys().zip(&parts) {
            s.push_str(&format!("pub {name}: {field_ty},\n"));
        }
        if c.host_irq {
            if irq_link {
                s.push_str("pub host_irq: ::rp1_link::notify::VectorOwner,\n");
            } else {
                s.push_str("pub host_irq: ::rp1_link::notify::HostIrq,\n");
            }
        }
        if c.doorbell.is_some() {
            s.push_str(&format!("pub doorbell: Doorbell{index},\n"));
        }
        if has_link {
            s.push_str(&format!("pub link: link::Proc{index}LinkInit,\n"));
        }
        if index == 1 && d.scmi_core() == 1 {
            s.push_str(
                "/// The SCMI server on proc1's IO_BANK1 line, started before `main` (`services.scmi`); \
                 `Err` when it does not serve.\n\
                 pub scmi: ::core::result::Result<::rp1_hal::scmi::Scmi<::rp1_rt::Proc1>, ::rp1_hal::platform::ScmiNotReady>,\n",
            );
        }
        if index == 0 {
            s.push_str("pub proc1: ::rp1_rt::Proc1Launcher,\n");
            if d.clock.authority == "rp1" {
                writeln!(
                    s,
                    "pub platform: ::rp1_hal::platform::Token<::rp1_rt::Proc{}>,",
                    d.scmi_core()
                )?;
            }
        }
        let resource_init = if owner_kick {
            "let mut resources = Self"
        } else if startup_pin.is_some() && index == 0 {
            "let resources = Self"
        } else {
            "Self"
        };
        // proc1's SCMI start bounds its waits with proc1's wait timer, before `main` has it.
        let scmi_start = index == 1 && d.scmi_core() == 1;
        let bind_wait_timer = |alarm: u8| {
            format!(
                "unsafe {{ ::rp1_hal::timer::WaitTimer::__bind::<{alarm}, {}, {index}>(\n\
                    ::rp1_hal::timer::Alarm::new(), ::rp1_rt::interrupt::Binding::new()) }}",
                26 + alarm
            )
        };
        let early_wait_timer = match wait_alarm {
            Some(alarm) if scmi_start => {
                format!("let mut wait_timer = {};\n", bind_wait_timer(alarm))
            }
            _ => String::new(),
        };
        s.push_str(&format!("_core: ::core::marker::PhantomData<::rp1_rt::Proc{index}>,\n}}\nimpl {ty} {{\n/// # Safety\n/// Runtime only, once on the owning core.\npub(crate) unsafe fn new() -> Self {{ {early_wait_timer}{resource_init} {{ _core: ::core::marker::PhantomData, pins: Proc{index}Pins {{\n_private: ::core::marker::PhantomData,\n"));
        for (pin, ty, constructor) in &pins {
            writeln!(
                s,
                "gpio{pin}: unsafe {{ ::rp1_hal::{ty}::{constructor}() }},"
            )?;
        }
        s.push_str("},\n");
        s.push_str(&format!(
            "irq: Proc{index}Irq {{\n_private: ::core::marker::PhantomData,\n"
        ));
        for line in &lines {
            let name = line.name;
            s.push_str(&format!(
                "{name}: unsafe {{ ::rp1_rt::interrupt::Binding::new() }},\n"
            ));
        }
        for pin in &c.gpio_irq {
            s.push_str(&format!(
                "gpio{pin}: unsafe {{ ::rp1_hal::gpio::PinIrq::new() }},\n"
            ));
        }
        s.push_str("},\n");
        for alarm in &c.timer {
            let ty = metadata::peripheral_type(&format!("TIMER.{alarm}"))?;
            s.push_str(&format!("TIMER_{alarm}: unsafe {{ <{ty}>::new() }},\n"));
        }
        if let Some(alarm) = c.periodic_alarm() {
            let ty = metadata::peripheral_type(&format!("TIMER.{alarm}"))?;
            writeln!(s, "periodic: unsafe {{ <{ty}>::new() }},")?;
        }
        if c.systick {
            s.push_str("systick: unsafe { ::rp1_hal::systick::SysTick::__new() },\n");
        }
        if let Some(safety) = &safety {
            s.push_str(&safety.fields[index].1);
        }
        if let Some(alarm) = wait_alarm.filter(|_| !scmi_start) {
            writeln!(s, "wait_timer: {},", bind_wait_timer(alarm))?;
        }
        if dma_irq {
            let irq = board::DMA_IRQ;
            let owner = board::IrqOwner::Instance(rp1_proto::BlockId::Dma).source_type();
            writeln!(
                s,
                "dma_irq: unsafe {{ ::rp1_hal::dma::Irq::__bind(\n\
                    ::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {irq}, {index}>::new()) }},"
            )?;
        }
        if dma_pool.is_some() {
            // SAFETY in the generated code: only the owning core's once-per-epoch
            // constructor can borrow this private, linker-aligned shared SRAM static.
            writeln!(
                s,
                "dma_pool: unsafe {{ ::rp1_hal::dma::Pool::__from_declared(\n\
                    &raw mut PROC{index}_DMA_MEMORY.0) }},"
            )?;
        }
        for (name, (_, init, _)) in c.instances.keys().zip(&parts) {
            s.push_str(&format!("{name}: {init},\n"));
        }
        if c.host_irq {
            if irq_link {
                s.push_str("host_irq: unsafe { ::rp1_link::notify::VectorOwner::__new() },\n");
            } else {
                s.push_str("host_irq: unsafe { ::rp1_link::notify::HostIrq::new() },\n");
            }
        }
        if c.doorbell.is_some() {
            s.push_str(&format!("doorbell: unsafe {{ Doorbell{index}::new() }},\n"));
        }
        if has_link {
            s.push_str(&format!("link: link::Proc{index}LinkInit::new(),\n"));
        }
        if index == 0 {
            s.push_str("proc1: unsafe { ::rp1_rt::Proc1Launcher::new() },\n");
            if d.clock.authority == "rp1" {
                let [r0, r1, r2] = d.linux_resets();
                // The only clk_sys rate v0.1 accepts, also when the declaration leaves it out.
                let sys_hz = d.clock.clk_sys_hz.unwrap_or(200_000_000);
                s.push_str(&format!("platform: unsafe {{ ::rp1_hal::platform::Token::new(::rp1_hal::linux_blocks::LinuxBlocks::new([{r0:#x}, {r1:#x}, {r2:#x}]), {sys_hz}, {}) }},\n", scmi_priority(d)));
            }
        }
        if scmi_start {
            // Last: the server starts once the other resources exist, before `main`, which
            // then gets the wait timer.
            writeln!(
                s,
                "scmi: unsafe {{ ::rp1_hal::scmi::Scmi::<::rp1_rt::Proc1>::__start({}, &mut wait_timer) }},\nwait_timer,",
                scmi_priority(d)
            )?;
        }
        if startup_pin.is_some() {
            s.push_str("};\n");
            if let Some(config) = wake.filter(|_| index == 0) {
                writeln!(
                    s,
                    "unsafe {{ ::rp1_link::generated::startup_advertise({}) }};",
                    config.offered_caps
                )?;
            }
            if owner_kick {
                s.push_str("resources.irq.IO_BANK0.enable();\nunsafe { ::rp1_link::notify::__startup_owner_enter() };\n");
            }
            s.push_str("resources } }\n");
        } else {
            s.push_str("} } }\n");
        }
    }
    if d.clock.authority == "rp1" {
        // Step 3 of the platform's prepare is the declared log, if there is one.
        let log = if d.log.is_some() {
            "super::log::init"
        } else {
            "|_| Ok(())"
        };
        let core = format!("::rp1_rt::Proc{}", d.scmi_core());
        let error = if d.scmi_core() == 1 {
            "::rp1_hal::platform::InitError<::rp1_hal::platform::ScmiNotReady>"
        } else {
            "::rp1_hal::platform::InitError"
        };
        let start = if d.scmi_core() == 1 {
            "`start(launched, &mut p.wait_timer)` on the result waits for proc1's SCMI server and brings up the relay and the link"
        } else {
            "`start` on the result brings up the SCMI server and the link"
        };
        s.push_str(&format!("pub mod platform {{\n/// Clocks, the blocks Linux owns, the log and a quiesced PCIe endpoint (`rp1_hal::platform`). proc0, once, before any driver; {start}.\npub fn prepare(core: &mut ::rp1_rt::Proc0, token: ::rp1_hal::platform::Token<{core}>) -> ::core::result::Result<::rp1_hal::platform::Prepared<{core}>, {error}> {{ token.prepare(core, {log}, |_| {{}}) }}\n/// [`prepare`] that runs `before_link` after the log, before the PCIe endpoint: lab only.\n#[cfg(feature = \"test-hooks\")]\n#[doc(hidden)]\npub fn __prepare_before_link(core: &mut ::rp1_rt::Proc0, token: ::rp1_hal::platform::Token<{core}>, before_link: impl FnOnce(&::rp1_hal::clocks::Clocks)) -> ::core::result::Result<::rp1_hal::platform::Prepared<{core}>, {error}> {{ token.prepare(core, {log}, before_link) }}\n}}\n"));
    }
    match &safety {
        Some(safety) => s.push_str(&safety.module),
        None => s.push_str("::rp1_rt::__safety_undeclared!();\n"),
    }
    if let Some(log) = &d.log {
        s.push_str(&format!("pub mod log {{\n#[unsafe(link_section=\".shared\")] static LOGGER: ::rp1_hal::logging::Logger = unsafe {{ ::rp1_hal::logging::Logger::new() }};\npub fn init(core: &mut ::rp1_rt::Proc0) -> Result<(),::rp1_hal::Error> {{ LOGGER.init(core,::rp1_hal::fugit::HertzU32::from_raw({})) }}\npub fn write(args: ::core::fmt::Arguments<'_>) -> ::core::fmt::Result {{ LOGGER.write(args) }}\npub fn dropped() -> u32 {{ ::rp1_hal::logging::dropped() }}\n}}\n",log.baudrate));
    }
    s.push_str(scmi_code(d));
    s.push_str("}\n");
    Ok(s)
}

fn pio_resource(
    source: &mut String,
    core: usize,
    pio: &metadata::PioSelection,
    lines: impl Iterator<Item = (&'static driver_irq::DriverIrq, &'static board::VerifiedIrq)>,
) -> Result<(String, String, Vec<u8>)> {
    let mut bindings = String::new();
    let mut routes = 0u8;
    for (driver, line) in lines {
        let number = driver.number(line)?;
        routes |= 1 << number;
        let irq = line.irq;
        let owner = line.owner.source_type();
        write!(
            bindings,
            "::rp1_hal::pio::__bind_irq::<{number}, {irq}, {core}>(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {irq}, {core}>::new());"
        )?;
    }
    let capability = if routes == 0 {
        String::new()
    } else {
        format!(", ::rp1_hal::pio::Irq<{core}, {routes}>")
    };
    let mask = pio.sms.iter().fold(0u8, |mask, &sm| mask | (1 << sm));
    writeln!(
        source,
        "/// The declared state machines.\npub struct PioStateMachines {{"
    )?;
    let mut sms = String::new();
    for &sm in &pio.sms {
        writeln!(
            source,
            "pub sm{sm}: ::rp1_hal::pio::UninitStateMachine<{sm}{capability}>,"
        )?;
        write!(sms, "sm{sm}: ::rp1_hal::pio::UninitStateMachine::__new(),")?;
    }
    writeln!(
        source,
        "}}\n/// Exclusive ownership of both PIO windows.\n\
         pub type PioParts = ::rp1_hal::pio::PioParts<{mask}, PioStateMachines>;"
    )?;
    // Pins remain unconfigured in ProcNPins until the application selects their roles.
    Ok((
        "PioParts".into(),
        format!("unsafe {{ {bindings}PioParts::__new(PioStateMachines {{ {sms} }}) }}"),
        Vec::new(),
    ))
}

/// Field type, initializer and bundled pins of an instance's resource.
/// UART, SPI and I²C also emit aliases for the required pin tuple and driver in `rp1`.
/// Managed ADC emits an alias for its pinless parts and initialized driver.
/// UART CTS/RTS stay in `pins` (rp1-hal has no flow control).
fn instance_resource(
    source: &mut String,
    name: &str,
    instance: &metadata::Instance,
    managed: Option<(&board::VerifiedIrq, usize)>,
) -> Result<(String, String, Vec<u8>)> {
    use metadata::Instance;
    let n = board::find_instance(name)
        .ok_or_else(|| format!("unknown instance {name}"))?
        .number;
    let (module, driver, signals) = match instance {
        Instance::Uart(p) => ("uart", "Uart", [("tx", p.tx), ("rx", p.rx)].to_vec()),
        Instance::I2c(p) => ("i2c", "I2c", [("sda", p.sda), ("scl", p.scl)].to_vec()),
        Instance::Spi(p) => (
            "spi",
            "Spi",
            [("sck", p.sck), ("mosi", p.mosi), ("miso", p.miso)].to_vec(),
        ),
        // PWM outputs are optional: keep the declared pins in ProcNPins, with a block token.
        Instance::Pwm(_) => {
            let Some((line, core)) = managed else {
                let ty = format!("::rp1_hal::pwm::Token<{n}>");
                return Ok((
                    ty.clone(),
                    format!("unsafe {{ <{ty}>::new() }}"),
                    Vec::new(),
                ));
            };
            let ty = format!("::rp1_hal::pwm::Token<{n}, ::rp1_hal::pwm::Irq<{core}>>");
            let irq = line.irq;
            let owner = line.owner.source_type();
            let init = format!(
                "unsafe {{ <{ty}>::__new(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {irq}, {core}>::new()) }}"
            );
            return Ok((ty, init, Vec::new()));
        }
        Instance::Dma(_) => unreachable!("DMA has a declaration-specific channel set"),
        Instance::Pio(_) => unreachable!("PIO has a declaration-specific SM set"),
        Instance::Adc {} => {
            let Some((line, core)) = managed else {
                let ty = "::rp1_hal::adc::Token";
                return Ok((ty.into(), format!("unsafe {{ {ty}::new() }}"), Vec::new()));
            };
            let module = "::rp1_hal::adc";
            let capability = format!("{module}::Irq<{n}, {core}>");
            writeln!(
                source,
                "/// Declared ADC parts including its FIFO interrupt capability.\npub type AdcParts = {module}::Parts<{capability}>;\n\
                 /// Initialized driver for the declared ADC.\npub type Adc = {module}::Adc<{capability}>;"
            )?;
            let irq = line.irq;
            let source_type = line.owner.source_type();
            let init = format!(
                "unsafe {{ AdcParts::__new(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{source_type}, {irq}, {core}>::new()) }}"
            );
            return Ok(("AdcParts".into(), init, Vec::new()));
        }
    };
    let pins = signals
        .iter()
        .map(|(role, pin)| pin.ok_or_else(|| format!("{name}.{role} is missing").into()))
        .collect::<Result<Vec<u8>>>()?;
    let pin_types = pins
        .iter()
        .map(|pin| format!("::rp1_hal::gpio::Pin<{pin}>"))
        .collect::<Vec<_>>();
    let alias = format!("{driver}{n}");
    let required = format!("{alias}Pins");
    let capability = managed
        .map(|(_, core)| format!(", ::rp1_hal::{module}::Irq<{n}, {core}>"))
        .unwrap_or_default();
    let role = match (instance, managed) {
        (Instance::I2c(_) | Instance::Spi(_), Some(_)) => {
            format!(", ::rp1_hal::{module}::Controller")
        }
        _ => String::new(),
    };
    writeln!(
        source,
        "/// Required pin routes for the declared `{name}`.\n\
         pub type {required} = ({});\n\
         /// Initialized driver for the declared `{name}`.\n\
         pub type {alias} = ::rp1_hal::{module}::{driver}<{n}, {required}{role}{capability}>;",
        pin_types.join(", "),
    )?;
    let parts = format!("::rp1_hal::{module}::Parts<{n}, {required}{capability}>");
    let token = format!("::rp1_hal::{module}::Token::new()");
    let mut builder = format!("::rp1_hal::{module}::Pins::<{n}>::builder()");
    for (role, _) in &signals {
        // The managed resource constructor wraps the whole builder in its unsafe block.
        if managed.is_some() {
            write!(builder, ".{role}(::rp1_hal::gpio::Pin::new())")?;
        } else {
            write!(builder, ".{role}(unsafe {{ ::rp1_hal::gpio::Pin::new() }})")?;
        }
    }
    let (ty, init) = if let Some((line, core)) = managed {
        let ty = format!("{alias}Parts");
        writeln!(
            source,
            "/// Declared parts including the driver's IRQ capability.\npub type {ty} = {parts};"
        )?;
        let irq = line.irq;
        let source_type = line.owner.source_type();
        let init = format!(
            "unsafe {{ {ty}::__new({token}, {builder}, ::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{source_type}, {irq}, {core}>::new()) }}"
        );
        (ty, init)
    } else {
        let init = format!("::rp1_hal::{module}::Parts::new(unsafe {{ {token} }}, {builder})");
        (parts, init)
    };
    Ok((ty, init, pins))
}

fn dma_resource(
    source: &mut String,
    core: usize,
    channels: &[u8],
    pio: bool,
    irq: bool,
) -> Result<(String, String, Vec<u8>)> {
    let ty = format!("Proc{core}Dma");
    let irq_core = irq.then_some(core);
    dma_channels(source, core, channels, &ty, false, irq_core)?;
    if pio {
        dma_channels(source, core, channels, &ty, true, irq_core)?;
    }
    Ok((
        ty.clone(),
        format!("{ty}(unsafe {{ ::rp1_hal::dma::Token::new() }})"),
        Vec::new(),
    ))
}

fn dma_channels(
    source: &mut String,
    core: usize,
    channels: &[u8],
    ty: &str,
    pio: bool,
    irq_core: Option<usize>,
) -> Result<()> {
    let (suffix, init) = if pio {
        ("PioChannels", "init_pio")
    } else {
        ("Channels", "init")
    };
    let initialized = format!("{ty}{suffix}");
    writeln!(
        source,
        "/// Initialized channels issued by the proc{core} DMA declaration.\n\
         #[non_exhaustive]\npub struct {initialized} {{"
    )?;
    let requests = match (pio, irq_core.is_some()) {
        (true, _) => ", ::rp1_hal::dma::PioRequests",
        (false, true) => ", ()",
        (false, false) => "",
    };
    let controller_type = irq_core.map(|core| format!("<{core}>")).unwrap_or_default();
    let channel_core = irq_core.map(|core| format!(", {core}")).unwrap_or_default();
    for n in channels {
        writeln!(
            source,
            "pub ch{n}: ::rp1_hal::dma::Channel<{n}{requests}{channel_core}>,"
        )?;
    }
    writeln!(
        source,
        "_controller: ::rp1_hal::dma::Dma{controller_type},\n}}"
    )?;
    if !pio {
        writeln!(
            source,
            "/// Controller owned by `proc{core}.dma`.\npub struct {ty}(::rp1_hal::dma::Token{controller_type});"
        )?;
    }
    writeln!(
        source,
        "impl {ty} {{\n\
            pub fn {init}(self, clocks: &::rp1_hal::clocks::Clocks) -> ::core::result::Result<\
                {initialized}, ::rp1_hal::InitError<Self, ::rp1_hal::dma::Error>> {{\n\
                #[allow(unused_mut)]\n\
                let mut controller = self.0.init(clocks).map_err(|e| e.map_parts(Self))?;\n\
                Ok({initialized} {{"
    )?;
    let issue_channel = if pio { "__pio_channel" } else { "channel" };
    for n in channels {
        writeln!(source, "ch{n}: unsafe {{ controller.{issue_channel}() }},")?;
    }
    writeln!(
        source,
        "_controller: controller,\n}})\n}}\n}}\n\
         impl {initialized} {{\n\
             /// Request graceful disable on every issued channel, then check all eight slots.\n\
             pub fn try_stop_all(&mut self) -> Result<(), ::rp1_hal::dma::Error> {{\n\
                 let result = Ok(());"
    )?;
    for n in channels {
        // Evaluate every recovery even if an earlier channel is still draining.
        writeln!(source, "let result = result.and(self.ch{n}.try_recover());")?;
    }
    writeln!(
        source,
        "        result.and_then(|()| self._controller.__check_idle())\n}}\n\
             /// Request stops, then recheck by timer IRQ until the earlier of end and 999 µs after entry.\n\
             pub fn stop_all_until(&mut self, wait: &mut ::rp1_hal::timer::WaitTimer,\n\
                 end: ::rp1_hal::timer::Deadline) -> Result<(), ::rp1_hal::dma::Error> {{\n\
                 ::rp1_hal::dma::__stop_until(wait, end, || self.try_stop_all())\n}}\n\
             /// Return the declaration's token after all channels prove idle.\n\
             pub fn try_free(mut self) -> Result<{ty}, ::rp1_hal::FreeError<Self, ::rp1_hal::dma::Error>> {{\n\
                 if let Err(error) = self.try_stop_all() {{\n\
                     return Err(::rp1_hal::FreeError::new(self, error));\n\
                 }}\n\
                 // SAFETY: this set owns all issued channels and just proved them idle.\n\
                 match unsafe {{ self._controller.__try_free() }} {{\n\
                     Ok(token) => Ok({ty}(token)),\n\
                     Err(e) => {{\n\
                         let (controller, error) = e.into_parts();\n\
                         Err(::rp1_hal::FreeError::new(Self {{ _controller: controller, ..self }}, error))\n\
                     }},\n\
                 }}\n}}\n\
             /// Wait in thread mode for a bounded stop before returning the token.\n\
             pub fn free_until(mut self, wait: &mut ::rp1_hal::timer::WaitTimer,\n\
                 end: ::rp1_hal::timer::Deadline) -> Result<{ty}, ::rp1_hal::FreeError<Self, ::rp1_hal::dma::Error>> {{\n\
                 match self.stop_all_until(wait, end) {{\n\
                     Ok(()) => self.try_free(),\n\
                     Err(error) => Err(::rp1_hal::FreeError::new(self, error)),\n\
                 }}\n}}\n}}"
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ("host_irq=true", None),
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
                    26 + alarm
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
            "[proc0]\nwait_timer='ALARM02'",
        ] {
            let d: metadata::Declaration = toml::from_str(declaration).unwrap();
            assert!(d.validate().is_err(), "{declaration}");
        }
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
                "unknown or unsupported peripheral 'TIMER.ALARM4'",
            ),
            (
                "[proc0]\nperiodic='alarm1'",
                "unknown or unsupported peripheral 'TIMER.alarm1'",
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
    fn dma_irq_fixture_is_exclusive_and_requires_a_wait_alarm() {
        for core in 0..2 {
            let input = format!("schema=3\n[proc{core}]\nwait_timer='ALARM1'\ndma={{}}");
            let mut decl: metadata::Declaration = toml::from_str(&input).unwrap();
            let baseline = decl.declaration_hash().unwrap();
            decl.dma_irq_fixture = Some(core);
            assert_ne!(decl.declaration_hash().unwrap(), baseline);
            let source = resources(&decl, &[], &decl.shm_layout().unwrap()).unwrap();
            assert!(source.contains(&format!("pub dma_irq: ::rp1_hal::dma::Irq<{core}>")));
            assert!(source.contains(&format!("crate::observe_irq(|| unsafe {{ ::rp1_hal::dma::Irq::<{core}>::__on_interrupt() }});")));
            assert!(source.contains(&format!("pub ch0: ::rp1_hal::dma::Channel<0, (), {core}>,")));
            assert!(source.contains(&format!("__rp1_p{core}_DMA")));
            assert!(!source.contains(&format!("__rp1_p{}_DMA", 1 - core)));
            assert!(!source.contains("impl sealed::Admitted for DMA"));

            decl.dma_irq_fixture = Some(1 - core);
            assert!(resources(&decl, &[], &decl.shm_layout().unwrap()).is_err());

            decl.dma_irq_fixture = Some(core);
            let owner = if core == 0 {
                &mut decl.proc0
            } else {
                &mut decl.proc1
            };
            owner.wait_timer = None;
            assert!(resources(&decl, &[], &decl.shm_layout().unwrap()).is_err());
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
            assert!(source.contains(&format!("pub dma_irq: ::rp1_hal::dma::Irq<{core}>")));
            assert!(source.contains(&format!("__rp1_p{core}_DMA")));
            assert!(!source.contains(&format!("__rp1_p{}_DMA", 1 - core)));
            assert!(!source.contains("DMA_IRQ_FIXTURE"));
            assert!(!source.contains("crate::observe_irq"));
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
                assert!(source.contains("pub ch0: ::rp1_hal::dma::Channel<0>,"));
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
    fn the_generated_before_link_hook_requires_test_hooks() {
        let d: metadata::Declaration = toml::from_str("[proc0]\n").unwrap();
        let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
        assert!(source.contains(
            "#[cfg(feature = \"test-hooks\")]\n#[doc(hidden)]\npub fn __prepare_before_link("
        ));
    }

    /// The probe calls rp1-link's test-hooks mapping, so only an image that asks for it in its
    /// build script gets it, whatever features other packages enable on rp1-build.
    #[test]
    fn only_a_probe_image_generates_the_probe_mapping() {
        let mut d: metadata::Declaration = toml::from_str(
            "link_wake='legacy'\n[proc1]\nhost_irq=true\n[[shm]]\nname='up'\nkind='ring'\n\
             core='proc1'\ndirection='rp1-to-linux'\nmessage='u32'\ndepth=4\n",
        )
        .unwrap();
        d.types
            .insert("u32".into(), metadata::TypeInfo::of::<u32>());
        let probe = |d: &metadata::Declaration| {
            let source = resources(d, &[], &d.shm_layout().unwrap()).unwrap();
            let at = source.find("pub fn __map_for_probe").unwrap();
            source[..at].lines().last().unwrap().to_owned()
        };
        assert_eq!(probe(&d), "#[cfg(any())]");
        d.map_probe = true;
        assert_eq!(probe(&d), "#[doc(hidden)]");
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
}
