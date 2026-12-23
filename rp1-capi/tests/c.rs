//! C programs compile, link and run against the header and both libraries.
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// The repository root, where the documented commands run.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

/// Where Cargo put `librp1.a` and `librp1.so` for this test.
fn libraries() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.parent().unwrap().to_owned()
}

/// Run `command` at the repository root with `librp1` from this build and the program in `out`.
fn build(command: &str, out: &Path) {
    let libraries = libraries();
    if command.contains("-lrp1") {
        // The linker would silently take the archive instead.
        assert!(libraries.join("librp1.so").exists());
    }
    let mut args = command.split_whitespace().map(|arg| match arg {
        "ping" => out.to_str().unwrap().to_owned(),
        arg => arg.replace("target/release", libraries.to_str().unwrap()),
    });
    let output = Command::new(args.next().unwrap())
        .args(args)
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{command}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run(program: &Path) -> Output {
    Command::new(program)
        .env("LD_LIBRARY_PATH", libraries())
        .output()
        .unwrap()
}

const STATIC: &str = "cc -std=c11 -Wall -Wextra -Werror -Irp1-capi/include \
                      rp1-capi/examples/ping.c target/release/librp1.a -o ping";
const SHARED: &str = "cc -std=c11 -Wall -Wextra -Werror -Irp1-capi/include \
                      rp1-capi/examples/ping.c -Ltarget/release -lrp1 -o ping";

#[test]
fn every_symbol_has_its_published_type_and_value() {
    let dir = tempfile::tempdir().unwrap();
    for (name, command) in [("static", STATIC), ("shared", SHARED)] {
        let program = dir.path().join(name);
        build(&command.replace("examples/ping.c", "tests/abi.c"), &program);
        let output = run(&program);
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn the_documented_commands_build_the_example() {
    let page = std::fs::read_to_string(root().join("docs/c-client.md")).unwrap();
    let page = page.replace("\\\n", " ");
    let page: Vec<_> = page.split_whitespace().collect();
    let page = page.join(" ");
    let dir = tempfile::tempdir().unwrap();
    for (name, command) in [("static", STATIC), ("shared", SHARED)] {
        assert!(page.contains(command), "docs/c-client.md lacks: {command}");
        let program = dir.path().join(name);
        build(command, &program);
        // Without RP1 the example ends at its first call. Never run it on a machine with RP1.
        if Path::new("/sys/firmware/devicetree/base/rp1-firmware").exists() {
            continue;
        }
        let output = run(&program);
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.starts_with("rp1_open: ") && stderr.ends_with(" (-3)\n"),
            "{stderr}"
        );
    }
}
