//! Review 3 #1: raw-address scratch must never overlap the image. The linker script names the
//! fixed scratch floor and asserts the image ends below it; keep both tied to rp1-proto.

const LINK_X: &str = include_str!("../link.x");

fn hex(s: &str) -> u32 {
    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).unwrap()
}

#[test]
fn image_is_asserted_below_the_fixed_scratch_floor() {
    let link = LINK_X
        .lines()
        .find(|l| l.trim_start().starts_with("LINK "))
        .expect("LINK memory region");
    let origin = link
        .split("ORIGIN =")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap();
    assert_eq!(hex(origin), rp1_proto::LINK_START);
    assert!(LINK_X.contains("__rp1_fixed_scratch_floor = ORIGIN(LINK);"));
    assert!(LINK_X.contains("ASSERT(__image_end <= __rp1_fixed_scratch_floor,"));
}

#[test]
fn per_core_irq_tables_are_retained_and_aligned() {
    assert!(LINK_X.contains("EXTERN(__RP1_IRQS0 __RP1_IRQS1)"));
    for core in 0..2 {
        assert!(LINK_X.contains(&format!("KEEP(*(.vectors.proc{core}.irq))")));
    }
    assert!(LINK_X.contains("__vectors0_end = .;\n    . = ALIGN(512); __vectors1 = .;"));
    assert!(LINK_X.contains("ASSERT(__vectors0_end - __vectors0 == 320,"));
    assert!(LINK_X.contains("ASSERT(SIZEOF(.vectors) == 832,"));
}

#[test]
fn resident_text_comes_first_in_the_cold_section() {
    let cold = LINK_X.split(".text.cold : ALIGN(4) {").nth(1).unwrap();
    let cold = &cold[..cold.find("> SRAM :code").unwrap()];
    let resident = cold.find("*(.text.rp1_cold.rp1_resident.*)").unwrap();
    assert!(cold.find("__rp1_resident_text = .;").unwrap() < resident);
    assert!(resident < cold.find("__rp1_resident_text_end = .;").unwrap());
    assert!(resident < cold.find("*(.text.rp1_cold .text.rp1_cold.*)").unwrap());
}

#[test]
fn resident_isram_comes_first_in_the_isram_section() {
    let isram = LINK_X.split(".isram : ALIGN(4) {").nth(1).unwrap();
    let isram = &isram[..isram.find("> ISRAM AT> SRAM :isram").unwrap()];
    let resident = isram.find("*(.isram.rp1_resident.*)").unwrap();
    assert!(
        isram.find("__sisram = .;").unwrap() < isram.find("__rp1_resident_isram = .;").unwrap()
    );
    assert!(isram.find("__rp1_resident_isram = .;").unwrap() < resident);
    assert!(resident < isram.find("__rp1_resident_isram_end = .;").unwrap());
    assert!(resident < isram.find("*(.isram .isram.*)").unwrap());
}
