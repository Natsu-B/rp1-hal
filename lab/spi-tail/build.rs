use std::{env, fs, path::Path};

fn main() {
    rp1_build::configure_with_manifest(Path::new("Cargo.toml"), &[]).unwrap();
    let out = env::var_os("OUT_DIR").unwrap();
    let generated = Path::new(&out).join("rp1.rs");
    let mut source = fs::read_to_string(&generated).unwrap();
    for n in [0, 1, 3] {
        let call = format!("unsafe {{ ::rp1_hal::spi::__on_interrupt::<{n}, 0>() }}");
        assert_eq!(source.matches(&format!("{call};")).count(), 1);
        source = source.replace(&format!("{call};"), &format!("crate::device(|| {call});"));
    }
    let timer = "unsafe { ::rp1_hal::timer::WaitTimer::__on_interrupt::<1>() };";
    assert_eq!(source.matches(timer).count(), 1);
    source = source.replace(timer, "crate::alarm();");
    fs::write(generated, source).unwrap();

    println!("cargo:rerun-if-changed=harness/HW-BOUNDS.md");
    let bounds = fs::read_to_string("harness/HW-BOUNDS.md").unwrap();
    let window = bounds
        .lines()
        .find_map(|line| line.strip_prefix("Launch-to-return window: ["))
        .unwrap()
        .strip_suffix(") µs")
        .unwrap();
    let (lo, hi) = window.split_once(", ").unwrap();
    let (lo, hi): (u32, u32) = (lo.parse().unwrap(), hi.parse().unwrap());
    assert!(lo < hi);
    fs::write(
        Path::new(&out).join("launch_window.rs"),
        format!("const LAUNCH_WINDOW: core::ops::Range<u32> = {lo}..{hi};"),
    )
    .unwrap();
}
