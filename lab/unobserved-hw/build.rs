use rp1_build::metadata::TypeInfo;

fn main() {
    rp1_build::configure_with_types(&[("Round", TypeInfo::of::<[u32; 4]>())]).unwrap();
}
