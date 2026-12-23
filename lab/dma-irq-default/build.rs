#[path = "../ping-word-messages.rs"]
mod messages;

fn main() {
    if cfg!(feature = "proc0") {
        rp1_build::configure_with_manifest(
            std::path::Path::new("proc0.toml"),
            &rp1_build::message_types::<messages::Types>().unwrap(),
        )
        .unwrap();
    } else {
        rp1_build::configure_messages::<messages::Types>().unwrap();
    }
}
