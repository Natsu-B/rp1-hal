rp1_build::messages!(Types = [u32]);

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        rp1_build::__configure_delivery_fixture(&rp1_build::message_types::<Types>().unwrap())
            .unwrap();
    }
}
