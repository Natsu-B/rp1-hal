#[path = "../ping-word-messages.rs"]
mod messages;

use std::{env, fs, path::Path, path::PathBuf};

fn main() {
    let (core, manifest) = if cfg!(feature = "proc0") {
        (0, "proc0.toml")
    } else {
        (1, "Cargo.toml")
    };
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &rp1_build::message_types::<messages::Types>().unwrap(),
    )
    .unwrap();

    // Keep the generated IRQ40 binding and ISRAM placement. This fixture replaces the
    // dispatcher's call with rp1-hal's observed dispatcher (`test-hooks`), wrapped to time
    // delivery and read the fired bitmap. Exactly one replaced dispatcher means the owner core
    // has its IRQ40 handler.
    let generated = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let source = fs::read_to_string(&generated).unwrap();
    let dispatch = format!("unsafe {{ ::rp1_hal::dma::Irq::<{core}>::__on_interrupt() }};");
    assert_eq!(source.matches(&dispatch).count(), 1);
    fs::write(
        generated,
        source.replace(
            &dispatch,
            &format!(
                "crate::observe_irq(|| unsafe {{ ::rp1_hal::dma::Irq::<{core}>::__on_interrupt_observed() }});"
            ),
        ),
    )
    .unwrap();
}
