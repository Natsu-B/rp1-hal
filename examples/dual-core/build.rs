use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    let legacy = cfg!(any(feature = "legacy", feature = "ping-poll"));
    assert!(
        !legacy || !cfg!(feature = "link-wake"),
        "select one link profile"
    );
    let manifest = if cfg!(feature = "ping-test") && !legacy {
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
