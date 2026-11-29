fn main() {
    let manifest = if cfg!(feature = "proc0") {
        "proc0.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        manifest.as_ref(),
        &[("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())],
    )
    .unwrap();
}
