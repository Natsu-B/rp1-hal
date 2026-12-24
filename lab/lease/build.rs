include!("src/message.rs");
rp1_build::messages!(Types = [Target]);

use std::{env, fs, path::Path, path::PathBuf};

fn main() {
    let control = env::var_os("CARGO_FEATURE_CONTROL").is_some();
    let manifest = if control {
        "control.toml"
    } else {
        "Cargo.toml"
    };
    println!("cargo:rerun-if-changed={manifest}");
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &rp1_build::message_types::<Types>().unwrap(),
    )
    .unwrap();
    if control {
        return;
    }
    // The generated SysTick handler of the monitor runs its tick through src/probe.rs.
    let generated = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let source = fs::read_to_string(&generated).unwrap();
    let from = "::rp1_hal::safety::__monitor_tick::<100000>(&TABLE)";
    assert_eq!(source.matches(from).count(), 1, "{from}");
    fs::write(
        &generated,
        source.replace(from, "crate::probe::monitor_tick::<100000>(&TABLE)"),
    )
    .unwrap();
}
