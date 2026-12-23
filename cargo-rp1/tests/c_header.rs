//! Run the command as a user would, in a workspace separate from cargo-rp1.
use std::{fs, path::Path, process::Command};

fn schema(dir: &Path, name: &str, source: &str) {
    let proto = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rp1-proto");
    let package = dir.join(name);
    fs::create_dir(&package).unwrap();
    fs::write(package.join("lib.rs"), source).unwrap();
    fs::write(
        package.join("Cargo.toml"),
        format!(
            r#"
[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
[lib]
path = "lib.rs"
[dependencies]
rp1-proto = {{ path = {} }}
[features]
default = ["original"]
original = []
shifted = []
"#,
            toml::Value::String(proto.display().to_string())
        ),
    )
    .unwrap();
}

#[test]
fn literal_ids_and_c_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"identity\", \"renamed\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::copy("../Cargo.lock", root.join("Cargo.lock")).unwrap();
    // Keep the original crate name for the old path-based derive and all its const vectors.
    schema(
        root,
        "identity",
        concat!(
            include_str!("../../rp1-proto/tests/identity.rs"),
            r#"
#[derive(Clone, Copy, rp1_proto::Message)]
#[repr(C)]
#[message(name = "acme.Timing.v1")]
struct Timing {
    _pad: u16,
    _reserved: u16,
    delta_t: u32,
}
#[cfg(all(feature = "original", feature = "shifted"))]
rp1_proto::messages!(pub Types = [Timing, "OtherPair" => [Target; 2]]);
#[cfg(all(feature = "original", not(feature = "shifted")))]
rp1_proto::messages!(pub Types = [
    u8, i8, u16, i16, u32, i32, u64, i64, f32, f64, "Ping" => u32, "Pong" => u32,
    "msgs::Batch" => Batch, "Pair" => [Target; 2], "Matrix" => [[u16; 3]; 2],
    Target, Revised, Pinned, Short, Timing,
]);
#[cfg(all(feature = "shifted", not(feature = "original")))]
rp1_proto::messages!(pub Types = [Shifted, Unsigned]);
#[cfg(not(any(feature = "original", feature = "shifted")))]
rp1_proto::messages!(pub Types = [Long]);
"#
        ),
    );
    schema(
        root,
        "renamed",
        r#"
#![no_std]
mod moved {
    #[derive(Clone, Copy, rp1_proto::Message)]
    #[repr(C)]
    #[message(name = "acme.Target.v1")]
    pub struct Command(pub i32, pub i32);
}
const _: () = assert!(<moved::Command as rp1_proto::Message>::TYPE_ID == 0xe2e69b610c850d35);
rp1_proto::messages!(pub Types = ["Command" => moved::Command]);
"#,
    );
    for (variant, args) in [
        ("SHARED", &["identity", "--features", "shifted"][..]),
        ("ORIGINAL", &["identity"][..]),
        (
            "SHIFTED",
            &["identity", "--no-default-features", "--features", "shifted"],
        ),
        ("LONGER", &["identity", "--no-default-features"]),
        ("RENAMED", &["renamed"]),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-rp1"))
            .current_dir(root)
            .env("CARGO_NET_OFFLINE", "true")
            .args(["rp1", "c-header", "--types"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if variant == "SHARED" {
            fs::write(root.join("shared.h"), output.stdout).unwrap();
            continue;
        }
        fs::write(root.join("messages.h"), output.stdout).unwrap();
        if let Some(dir) = std::env::var_os("RP1_TEST_C_HEADERS") {
            let dest = Path::new(&dir).join(variant);
            fs::create_dir_all(&dest).unwrap();
            for file in ["messages.h", "shared.h"] {
                fs::copy(root.join(file), dest.join(file)).unwrap();
            }
        }
        let exe = root.join(variant);
        assert!(
            Command::new("cc")
                .args([
                    "-std=c11",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-I../rp1-capi/include",
                    "-I"
                ])
                .arg(root)
                .arg(format!("-D{variant}"))
                .arg("tests/fixtures/identity.c")
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        assert!(Command::new(exe).status().unwrap().success(), "{variant}");
    }
}
