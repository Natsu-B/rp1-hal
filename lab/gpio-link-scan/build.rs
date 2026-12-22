fn main() {
    if cfg!(feature = "edges") {
        rp1_build::configure_with_manifest("edges.toml".as_ref(), &[]).unwrap();
    } else {
        rp1_build::configure().unwrap();
    }
}
