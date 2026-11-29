use std::path::Path;

fn main() {
    let (core, manifest) = if cfg!(feature = "proc0") {
        (0, "proc0.toml")
    } else {
        (1, "Cargo.toml")
    };
    let types = [("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())];
    rp1_build::__configure_dma_irq_fixture(Path::new(manifest), core, &types).unwrap();
}
