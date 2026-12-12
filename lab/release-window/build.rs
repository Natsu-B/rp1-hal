use std::{path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    // rp1-build also reruns this script when HEAD moves, so the commit stays current.
    rp1_build::configure_with_manifest(Path::new("Cargo.toml"), &[]).unwrap();
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|c| c.len() == 40)
        .unwrap_or_else(|| "none".into());
    println!("cargo:rustc-env=RWIN_COMMIT={commit}");
}
