use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    let poll = cfg!(feature = "ping-poll");
    let probe = cfg!(feature = "ping-test") && !poll;
    let gpio = cfg!(feature = "gpio-link-test");
    let custom = cfg!(feature = "custom-link-test");
    let baseline = cfg!(feature = "baseline-irq");
    let managed_startup = !(probe || poll || baseline || gpio || custom);
    for (name, enabled) in [
        ("managed_startup", managed_startup),
        ("irq_default", !probe && !poll),
        ("wake_probe", probe),
    ] {
        println!("cargo::rustc-check-cfg=cfg({name})");
        if enabled {
            println!("cargo::rustc-cfg={name}");
        }
    }
    assert!(
        [gpio, custom, poll, probe, baseline]
            .into_iter()
            .filter(|&selected| selected)
            .count()
            <= 1
            && !(poll && cfg!(feature = "link-wake")),
        "select one link profile"
    );
    let manifest = if gpio {
        "profiles/wake-gpio.toml"
    } else if custom {
        "profiles/wake-custom.toml"
    } else if probe {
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
            "profiles/wake-local.toml"
        } else {
            "profiles/wake.toml"
        }
    } else if poll {
        "profiles/poll.toml"
    } else if cfg!(feature = "baseline-poll") {
        "profiles/baseline-poll.toml"
    } else {
        "profiles/default.toml"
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
