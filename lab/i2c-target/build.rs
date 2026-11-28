use std::{env, fs, path::Path};

fn main() {
    rp1_build::configure_with_manifest(Path::new("Cargo.toml"), &[]).unwrap();
    let file = Path::new(&env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let mut source = fs::read_to_string(&file).unwrap();
    for (instance, core) in [(2, 0), (3, 1)] {
        let call = format!("unsafe {{ ::rp1_hal::i2c::__on_interrupt::<{instance}, {core}>() }}");
        assert_eq!(source.matches(&format!("{call};")).count(), 1);
        source = source.replace(&format!("{call};"), &format!("crate::stamp(|| {call});"));
    }
    fs::write(file, source).unwrap();
}
