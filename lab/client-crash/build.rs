use ping_protocol::client_crash::{Numbered, Value};
type Word = u32;
rp1_build::messages!(Types = [Numbered, Value, Word]);

fn main() {
    rp1_build::configure_messages::<Types>().unwrap();
}
