include!("src/message.rs");
include!("src/target.rs");
rp1_build::messages!(Types = [Sample, Target]);

use std::path::Path;

fn main() {
    let manifest = if cfg!(feature = "lease") {
        "lease.toml"
    } else if cfg!(feature = "safety") {
        "safety.toml"
    } else if cfg!(feature = "outputs") {
        "outputs.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &rp1_build::message_types::<Types>().unwrap(),
    )
    .unwrap();
}
