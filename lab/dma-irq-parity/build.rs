use std::{env, fs, path::Path, path::PathBuf};

fn main() {
    let (core, manifest) = if cfg!(feature = "proc0") {
        (0, "proc0.toml")
    } else {
        (1, "Cargo.toml")
    };
    let types = [("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())];
    rp1_build::configure_with_manifest(Path::new(manifest), &types).unwrap();

    // Keep the generated IRQ40 binding and ISRAM placement. This fixture wraps the dispatcher's
    // call site to time delivery and read the fired bitmap. Exactly one wrapped dispatcher
    // means the owner core has its IRQ40 handler.
    let generated = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let source = fs::read_to_string(&generated).unwrap();
    let dispatch = format!("unsafe {{ ::rp1_hal::dma::Irq::<{core}>::__on_interrupt() }}");
    assert_eq!(source.matches(&format!("{dispatch};")).count(), 1);
    fs::write(
        generated,
        source.replace(
            &format!("{dispatch};"),
            &format!("crate::observe_irq(|| {dispatch});"),
        ),
    )
    .unwrap();
}
