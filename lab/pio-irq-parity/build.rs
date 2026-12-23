#[path = "../ping-word-messages.rs"]
mod messages;

fn main() {
    let manifest = if cfg!(feature = "proc0") {
        "proc0.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        manifest.as_ref(),
        &rp1_build::message_types::<messages::Types>().unwrap(),
    )
    .unwrap();
}
