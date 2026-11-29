fn main() {
    let types = [("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())];
    if cfg!(feature = "proc0") {
        rp1_build::configure_with_manifest(std::path::Path::new("proc0.toml"), &types).unwrap();
    } else {
        rp1_build::configure_with_types(&types).unwrap();
    }
}
