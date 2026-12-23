#[allow(dead_code)]
#[path = "../ping-client/src/bin/ring-lap/payload.rs"]
mod payload;
use payload::Lap;
rp1_build::messages!(Types = [Lap]);

fn main() {
    rp1_build::configure_messages::<Types>().unwrap();
}
