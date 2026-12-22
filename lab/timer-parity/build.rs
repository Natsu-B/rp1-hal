fn main() {
    if cfg!(feature = "periodic") {
        rp1_build::configure_with_manifest("periodic.toml".as_ref(), &[]).unwrap();
    } else {
        rp1_build::configure().unwrap();
    }
}
