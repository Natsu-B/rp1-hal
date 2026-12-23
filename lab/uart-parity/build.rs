include!("src/message.rs");
rp1_build::messages!(Types = [Report]);

#[path = "../serial-parity-build.rs"]
mod build;

fn main() {
    if cfg!(feature = "uart0-report") {
        return;
    }
    build::configure(
        "uart",
        1,
        &[0, 2, 3, 4],
        &rp1_build::message_types::<Types>().unwrap(),
    );
}
