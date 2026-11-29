use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    let legacy = cfg!(any(feature = "legacy", feature = "ping-poll"));
    let lab_startup_poll = cfg!(any(
        feature = "ping-test",
        feature = "baseline-irq",
        feature = "gpio-link-test",
        feature = "custom-link-test"
    )) && !cfg!(feature = "legacy");
    for (name, enabled) in [
        ("irq_link", !legacy),
        ("managed_startup", !lab_startup_poll),
        ("irq_default", !legacy && !cfg!(feature = "ping-test")),
        ("legacy_irq", legacy && !cfg!(feature = "ping-poll")),
    ] {
        println!("cargo::rustc-check-cfg=cfg({name})");
        if enabled {
            println!("cargo::rustc-cfg={name}");
        }
    }
    let gpio = cfg!(feature = "gpio-link-test");
    let custom = cfg!(feature = "custom-link-test");
    let probe = cfg!(feature = "ping-test");
    let baseline = cfg!(feature = "baseline-irq");
    assert!(
        !(gpio && custom)
            && (!(gpio || custom) || !(legacy || probe))
            && (!legacy || !cfg!(feature = "link-wake"))
            && (!baseline || !(gpio || custom || legacy || probe)),
        "select one link profile"
    );
    let manifest = if gpio {
        "../../lab/ping/dual-core-wake-gpio.toml"
    } else if custom {
        "../../lab/ping/dual-core-wake-custom.toml"
    } else if probe && !legacy {
        assert!(
            !cfg!(all(
                feature = "ping-control-local",
                feature = "ping-wait-api"
            )),
            "control load and wait probes use separate images"
        );
        assert!(
            !cfg!(all(
                feature = "ping-control",
                any(feature = "ping-control-local", feature = "ping-wait-api")
            )),
            "select one control or wait profile"
        );
        if cfg!(any(
            feature = "ping-control-local",
            feature = "ping-wait-api"
        )) {
            "../../lab/ping/dual-core-wake-local.toml"
        } else {
            "../../lab/ping/dual-core-wake.toml"
        }
    } else if cfg!(feature = "ping-poll") {
        "../../lab/ping/dual-core-poll.toml"
    } else if cfg!(feature = "legacy") {
        "../../lab/ping/dual-core-legacy.toml"
    } else if cfg!(feature = "baseline-poll") {
        "../../lab/ping/dual-core-baseline-poll.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        Path::new(manifest),
        &[
            ("Ping", TypeInfo::of::<u32>()),
            ("Pong", TypeInfo::of::<u32>()),
            ("Nonce", TypeInfo::of::<u32>()),
        ],
    )
    .unwrap();
}
