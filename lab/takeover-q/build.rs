use rp1_build::metadata::TypeInfo;

fn main() {
    rp1_build::configure_with_types(&[
        ("Scratch", TypeInfo::of::<[u32; 62]>()),
        ("Value", TypeInfo::of::<[u32; 8]>()),
    ])
    .unwrap();
}
