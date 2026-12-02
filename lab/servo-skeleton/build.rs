use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    let manifest = if cfg!(feature = "safety") {
        "safety.toml"
    } else if cfg!(feature = "outputs") {
        "outputs.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &[("Sample", TypeInfo::of::<[u32; 4]>())],
    )
    .unwrap();
}
