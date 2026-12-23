//! `include/rp1.h` is what cbindgen generates from the sources.
use std::path::Path;

#[test]
fn the_checked_in_header_is_current() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = cbindgen::Config::from_file(root.join("cbindgen.toml")).unwrap();
    let builder = cbindgen::Builder::new()
        .with_config(config)
        .with_src(root.join("src/lib.rs"));
    let mut generated = Vec::new();
    builder.generate().unwrap().write(&mut generated);
    let generated = String::from_utf8(generated).unwrap();

    let header = root.join("include/rp1.h");
    if std::env::var_os("RP1_CAPI_BLESS").is_some() {
        std::fs::write(&header, &generated).unwrap();
    }
    assert!(
        std::fs::read_to_string(&header).unwrap_or_default() == generated,
        "include/rp1.h is stale: run RP1_CAPI_BLESS=1 cargo test -p rp1-capi --test header"
    );
}
