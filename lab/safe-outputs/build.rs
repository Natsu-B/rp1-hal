use std::{env, fs, path::PathBuf};

fn main() {
    rp1_build::configure().unwrap();

    // Route the generated SysTick handlers and the monitor/backstop starts through this lab's
    // instrumentation (src/probe.rs). The handlers keep their generated export names and ISRAM
    // placement; each call is replaced exactly once.
    let generated = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("rp1.rs");
    let mut source = fs::read_to_string(&generated).unwrap();
    for (from, to) in [
        (
            "::rp1_hal::safety::__monitor_tick::<0>(&TABLE)",
            "crate::probe::monitor_tick(&TABLE)",
        ),
        (
            "::rp1_hal::safety::__backstop_tick(&TABLE)",
            "crate::probe::backstop_tick(&TABLE)",
        ),
        (
            "::rp1_hal::safety::__start_monitor(&safety::TABLE)",
            "crate::probe::start_monitor(&safety::TABLE)",
        ),
        (
            "::rp1_hal::safety::__start_backstop(&safety::TABLE, ",
            "crate::probe::start_backstop(&safety::TABLE, ",
        ),
    ] {
        assert_eq!(source.matches(from).count(), 1, "{from}");
        source = source.replace(from, to);
    }
    fs::write(generated, source).unwrap();
}
