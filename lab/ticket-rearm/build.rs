use rp1_build::metadata::TypeInfo;

fn main() {
    rp1_build::configure_with_types(&[("Rearm", TypeInfo::of::<[u32; 4]>())]).unwrap();
}
