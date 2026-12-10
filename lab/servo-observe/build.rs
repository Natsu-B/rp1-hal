use std::path::Path;

fn main() {
    let manifest = if cfg!(feature = "trips") {
        "trips.toml"
    } else {
        "Cargo.toml"
    };
    println!("cargo:rerun-if-changed={manifest}");
    rp1_build::configure_with_manifest(Path::new(manifest), &[]).unwrap();
}
