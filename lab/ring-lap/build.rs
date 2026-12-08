use rp1_build::metadata::TypeInfo;

fn main() {
    rp1_build::configure_with_types(&[("Lap", TypeInfo::of::<[u32; 64]>())]).unwrap();
}
