fn main() {
    assert!(
        [
            cfg!(feature = "quarantine"),
            cfg!(feature = "tx-probe"),
            cfg!(feature = "tx-campaign"),
            cfg!(feature = "tx-matrix"),
        ]
        .into_iter()
        .filter(|&enabled| enabled)
        .count()
            <= 1,
        "select one PIO DMA proof image"
    );
    rp1_build::configure_with_types(&[("PingWord", rp1_build::metadata::TypeInfo::of::<u32>())])
        .unwrap();
}
