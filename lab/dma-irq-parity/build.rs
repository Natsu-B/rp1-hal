use std::{env, fs, path::Path};

fn main() {
    let (core, manifest) = if cfg!(feature = "proc0") {
        (0, "proc0.toml")
    } else {
        (1, "Cargo.toml")
    };
    let types = [("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())];
    rp1_build::__configure_dma_irq_fixture(Path::new(manifest), core, &types).unwrap();

    let generated = Path::new(&env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let source = fs::read_to_string(&generated).unwrap();
    let call = format!("unsafe {{ ::rp1_hal::dma::Irq::<{core}>::__on_interrupt() }}");
    assert_eq!(source.matches(&format!("{call};")).count(), 1);
    fs::write(
        generated,
        source.replace(
            &format!("{call};"),
            &format!("crate::observe_irq(|| {call});"),
        ),
    )
    .unwrap();
}
