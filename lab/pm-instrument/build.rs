fn main() {
    rp1_build::configure_with_types(&[("Ping", rp1_build::metadata::TypeInfo::of::<u32>())])
        .unwrap();
}
