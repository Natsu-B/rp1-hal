#[path = "../../ping-firmware/messages.rs"]
mod messages;

fn main() {
    rp1_build::configure_messages::<messages::Types>().unwrap();
}
