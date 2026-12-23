include!("src/message.rs");
rp1_build::messages!(Types = [Rearm]);

fn main() {
    rp1_build::configure_messages::<Types>().unwrap();
}
