use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    assert!(
        !(cfg!(feature = "proc0-link") && cfg!(feature = "local-i2c")),
        "select only one irq-proof profile"
    );
    let types = [
        ("Sample", TypeInfo::of::<[u32; 4]>()),
        ("Control", TypeInfo::of::<[u32; 16]>()),
        ("Bulk", TypeInfo::of::<[u32; 262144]>()),
    ];
    let manifest = if cfg!(feature = "proc0-link") {
        "proc0-link.toml"
    } else if cfg!(feature = "local-i2c") {
        "local-i2c.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(Path::new(manifest), &types).unwrap();
}
