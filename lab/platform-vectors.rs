//! Replaces proc0's platform vectors in a lab image. Include it as a module.
unsafe extern "C" {
    pub fn __rp1_p0_PCIE_OUT();
    pub fn __rp1_p0_PROC_MISC();
}

/// Call after platform init, which checks and installs the original vectors. The replacements
/// call the originals.
pub fn install(pcie: extern "C" fn(), scmi: extern "C" fn()) {
    // Only the lab writes the table, with proc0 interrupts briefly masked.
    rp1_rt::interrupt::__primask_free(|| unsafe {
        let vectors = (0xe000_ed08 as *const u32).read_volatile() as *mut usize;
        for (irq, original, replacement) in [
            (53, __rp1_p0_PCIE_OUT as *const (), pcie as *const ()),
            (57, __rp1_p0_PROC_MISC as *const (), scmi as *const ()),
        ] {
            let vector = vectors.add(16 + irq);
            assert_eq!(vector.read_volatile(), original as usize);
            vector.write_volatile(replacement as usize);
        }
        core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
    });
}
