//! Compile the schema in its own workspace, with its lockfile and feature resolution.
//! Link the host helper to the exact artifacts Cargo reports for this invocation.
use std::{
    collections::BTreeSet,
    error::Error,
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
};

#[cfg(test)]
mod emit;

pub fn run(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    let [flag, package, features @ ..] = args else {
        return Err("missing --types <package>".into());
    };
    if flag != "--types" {
        return Err("expected --types <package>".into());
    }
    let mut it = features.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--features") => {
                it.next().ok_or("missing features")?;
            }
            Some("--no-default-features") => (),
            _ => return Err(format!("unexpected argument {arg:?}").into()),
        }
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(&cargo)
        .args([
            "build",
            "--target",
            "host-tuple",
            "--lib",
            "--message-format=json-render-diagnostics",
            "-p",
        ])
        .arg(package)
        .args(features)
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err("schema build failed".into());
    }
    let id = Command::new(cargo)
        .arg("pkgid")
        .arg(package)
        .stderr(Stdio::inherit())
        .output()?;
    if !id.status.success() {
        return Err("cannot resolve schema package".into());
    }
    let id = std::str::from_utf8(&id.stdout)?.trim();
    let mut dirs = BTreeSet::new();
    let mut schema = None;
    let mut proto = None;
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let msg: serde_json::Value = serde_json::from_str(line)?;
        if msg["reason"] != "compiler-artifact" {
            continue;
        }
        for file in msg["filenames"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
        {
            let path = Path::new(file);
            if let Some(dir) = path.parent().filter(|d| d.ends_with("deps")) {
                dirs.insert(dir.to_owned());
            }
            if file.ends_with(".rlib") {
                if msg["package_id"] == id {
                    schema = Some(file.to_owned());
                }
                if msg["target"]["name"] == "rp1_proto" && proto.replace(file.to_owned()).is_some()
                {
                    return Err("ambiguous rp1-proto dependency".into());
                }
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("header.rs");
    let exe = dir.path().join("header");
    std::fs::write(
        &source,
        concat!(
            include_str!("c_header/emit.rs"),
            r#"
fn main() -> Result<(), String> {
    use rp1_proto::messages::Messages;
    print!("{}", header(schema::Types::TYPES)?);
    Ok(())
}
"#
        ),
    )?;
    let mut rustc = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    for dir in dirs {
        rustc.arg("-L").arg(dir);
    }
    let status = rustc
        .args(["--edition=2024", "-Cpanic=abort", "--extern"])
        .arg(format!("schema={}", schema.ok_or("missing schema rlib")?))
        .arg("--extern")
        .arg(format!("rp1_proto={}", proto.ok_or("missing rp1-proto")?))
        .arg(source)
        .arg("-o")
        .arg(&exe)
        .status()?;
    if !status.success() || !Command::new(exe).status()?.success() {
        return Err("C header generation failed".into());
    }
    Ok(())
}
