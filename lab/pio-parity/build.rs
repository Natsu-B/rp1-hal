#[path = "../ping-word-messages.rs"]
mod messages;

fn main() {
    let manifest = if cfg!(feature = "motion-pwm") {
        "motion-pwm.toml"
    } else if cfg!(feature = "motion") {
        "motion.toml"
    } else {
        "Cargo.toml"
    };
    rp1_build::configure_with_manifest(
        std::path::Path::new(manifest),
        &rp1_build::message_types::<messages::Types>().unwrap(),
    )
    .unwrap();
}
