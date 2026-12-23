include!("src/messages.rs");
rp1_build::messages!(Types = [Sample, Wide64, Wide256, Control, Bulk]);

fn main() {
    rp1_build::configure_messages::<Types>().unwrap();
}
