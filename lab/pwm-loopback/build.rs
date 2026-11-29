use std::{env, fs, path::Path};

fn main() {
    let reload = cfg!(feature = "reload-test");
    let core = usize::from(cfg!(feature = "reload-swapped"));
    let manifest = match (reload, core) {
        (true, 0) => "reload-0.toml",
        (true, _) => "reload-1.toml",
        _ => "Cargo.toml",
    };
    rp1_build::configure_with_manifest(manifest.as_ref(), &[]).unwrap();
    if reload {
        let out = env::var_os("OUT_DIR").unwrap();
        let generated = Path::new(&out).join("rp1.rs");
        let mut source = fs::read_to_string(&generated).unwrap();
        for (block, owner) in [(0, core), (1, 1 - core)] {
            let call = format!("unsafe {{ ::rp1_hal::pwm::__on_interrupt::<{block}, {owner}>() }}");
            assert_eq!(source.matches(&format!("{call};")).count(), 1);
            source = source.replace(&format!("{call};"), &format!("crate::observed({call});"));
        }
        fs::write(generated, source).unwrap();
    }
}
