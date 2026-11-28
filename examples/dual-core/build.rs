use rp1_build::metadata::TypeInfo;
use std::path::Path;

fn main() {
    let manifest = if cfg!(feature = "link-wake") {
        assert!(
            !cfg!(feature = "ping-poll"),
            "link-wake and ping-poll are separate profiles"
        );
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
