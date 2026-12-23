include!("../shm-types.rs");
rp1_build::messages!(Types = [Sample, Control, Bulk]);

use std::path::Path;

fn main() {
    assert!(
        !(cfg!(feature = "proc0-link") && cfg!(feature = "local-i2c")),
        "select only one irq-proof profile"
    );
    let manifest = if cfg!(feature = "proc0-link") {
        "proc0-link.toml"
    } else if cfg!(feature = "local-i2c") {
        "local-i2c.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &rp1_build::message_types::<Types>().unwrap(),
    )
    .unwrap();
}
