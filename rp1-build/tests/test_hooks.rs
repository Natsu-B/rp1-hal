//! Lab entry points that skip a protocol step exist only with a crate's `test-hooks` feature,
//! and only lab manifests enable it. Products and examples cannot reach them.

use std::fs;
use std::path::Path;

/// Each entry point and the source that defines it.
const HOOKS: &[(&str, &str)] = &[
    (
        "rp1-proto/src/shm/wait.rs",
        "fn __reader_asleep_without_readback",
    ),
    ("rp1-proto/src/shm/wait.rs", "fn __drain_without_readback"),
    ("rp1-proto/src/shm/wake.rs", "fn __arm_without_readback"),
    ("rp1-link/src/ring.rs", "fn __drain_without_readback"),
    ("rp1-link/src/ring.rs", "fn __set_arm_readback"),
    ("rp1-link/src/lib.rs", "fn __flush_probe_window"),
    ("rp1-link/src/generated.rs", "fn map_probe"),
    ("rp1-linux/src/lib.rs", "fn __send_without_readback"),
    ("rp1-linux/src/lib.rs", "fn __push_without_wake"),
    ("rp1-hal/src/platform/pcie.rs", "fn __map_shm_for_probe"),
    ("rp1-rt/src/status.rs", "fn __record_stop_before_park"),
    ("rp1-build/src/lib.rs", "fn __configure_delivery_fixture"),
];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

#[test]
fn every_hook_is_behind_test_hooks() {
    for (file, item) in HOOKS {
        let source = fs::read_to_string(root().join(file)).unwrap();
        let lines: Vec<_> = source.lines().collect();
        let at = lines
            .iter()
            .position(|line| line.contains(&format!("{item}(")))
            .unwrap_or_else(|| panic!("{item} not found in {file}"));
        // The cfg sits among the item's attributes, above its doc comment.
        let gated = lines[..at]
            .iter()
            .rev()
            .take_while(|line| {
                let line = line.trim_start();
                line.starts_with("#[") || line.starts_with("///")
            })
            .any(|line| line.contains("feature = \"test-hooks\""));
        assert!(gated, "{file}: {item} is not behind the test-hooks feature");
    }
    // The generated probe mapping is opted into by `__configure_with_probe` (behind
    // rp1-build `test-hooks`); rp1-build's unit tests check both outputs.
    let lib = fs::read_to_string(root().join("rp1-build/src/lib.rs")).unwrap();
    let at = lib.find("pub fn __configure_with_probe").unwrap();
    assert!(
        lib[..at]
            .lines()
            .rev()
            .take(4)
            .any(|l| l == "#[cfg(feature = \"test-hooks\")]")
    );
}

/// `test-hooks = [...]` or a named part such as `test-hooks-slot-timing = [...]`.
fn defines_hook_feature(line: &str) -> bool {
    line.split_once(" = ").is_some_and(|(name, _)| {
        name == "test-hooks"
            || name.strip_prefix("test-hooks-").is_some_and(|rest| {
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c == '-')
            })
    })
}

#[test]
fn only_lab_manifests_enable_test_hooks() {
    let mut offenders = Vec::new();
    let mut manifests = vec![root().join("Cargo.toml")];
    for dir in ["", "examples", "boot"] {
        for entry in fs::read_dir(root().join(dir)).unwrap() {
            let manifest = entry.unwrap().path().join("Cargo.toml");
            if manifest.is_file() {
                manifests.push(manifest);
            }
        }
    }
    for manifest in manifests {
        let text = fs::read_to_string(&manifest).unwrap();
        let mut dev = false;
        for line in text.lines() {
            if line.starts_with('[') {
                dev = line.contains("dev-dependencies");
            }
            // A crate may define its own feature (and forward it to its dependencies), and its
            // unit tests may use it.
            if !dev && line.contains("test-hooks") && !defines_hook_feature(line) {
                offenders.push(format!("{}: {line}", manifest.display()));
            }
        }
    }
    assert!(offenders.is_empty(), "{offenders:#?}");
    for removed in ["slot-mask-timing", "internal-delivery-fixture"] {
        for crate_dir in ["rp1-rt", "rp1-build"] {
            let text = fs::read_to_string(root().join(crate_dir).join("Cargo.toml")).unwrap();
            assert!(!text.contains(removed), "{crate_dir} still has {removed}");
        }
    }
}
