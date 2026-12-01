//! The write set of the probe (R2-0-PROBE.md §4, unchanged by the amendment). Every register or
//! vector-table write of this crate is one of these functions; nothing else in the crate writes
//! a register (lab/test_scmi_relay_probe.py checks the source, `static-check.sh` the image).
//! Each function writes one fixed address and is never inlined, so the static check can tie
//! every store of the image to one row of the table.
//!
//! The `.shared` words and the lab COMMAND word (row WS) are written by `main.rs` directly.

/// IO_BANK1 and IO_BANK0, `PROC1_INTF` at +0x114, SET alias +0x2000, CLR alias +0x3000.
pub const WA_SET: u32 = 0x400d_6114;
pub const WA_CLR: u32 = 0x400d_7114;
pub const WB_SET: u32 = 0x400d_2114;
pub const WB_CLR: u32 = 0x400d_3114;
/// The forced bit: bank 1 bit 0 (relay A), bank 0 bit 27 (relay B).
pub const BIT_A: u32 = 1 << 0;
pub const BIT_B: u32 = 1 << 27;

/// proc1's own NVIC (each core has its own at the same addresses).
pub const ICPR0: u32 = 0xe000_e280;
pub const ISER0: u32 = 0xe000_e100;
pub const ICER0: u32 = 0xe000_e180;
pub const IPR1: u32 = 0xe000_e401;
pub const ICPR1: u32 = 0xe000_e284;
pub const ISER1: u32 = 0xe000_e104;
pub const ISPR1: u32 = 0xe000_e204;
pub const ICER1: u32 = 0xe000_e184;
pub const IPR57: u32 = 0xe000_e439;
/// NVIC bits: line 0 (IO_BANK0), line 1 (IO_BANK1), line 57 in the second word.
pub const LINE0: u32 = 1 << 0;
pub const LINE1: u32 = 1 << 1;
pub const LINE57: u32 = 1 << (57 - 32);
/// Priority 6, the SCMI priority, as the NVIC byte.
pub const PRIORITY6: u8 = rp1_rt::interrupt::priority::encode(rp1_rt::interrupt::priority::SCMI);

unsafe extern "C" {
    /// proc1's vector table (rp1-rt link.x); proc1's VTOR points here (rp1-rt startup).
    static __vectors1: u32;
}
/// proc1's vector table entries of IRQ 1 (17) and IRQ 57 (73).
pub fn vector1_entry(irq: u32) -> *mut usize {
    unsafe { (core::ptr::addr_of!(__vectors1) as *mut usize).add(16 + irq as usize) }
}

#[inline(always)]
fn store(address: u32, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) };
}

/// WA-set (proc0): force bank-1 `PROC1_INTF` bit 0.
#[inline(never)]
pub fn wa_set() {
    store(WA_SET, BIT_A);
}
/// WA-clr (proc0, and proc1's IRQ 1 handler in LH): release bank-1 `PROC1_INTF` bit 0.
#[inline(never)]
pub fn wa_clr() {
    store(WA_CLR, BIT_A);
}
/// WB-set (proc0): force bank-0 `PROC1_INTF` bit 27.
#[inline(never)]
pub fn wb_set() {
    store(WB_SET, BIT_B);
}
/// WB-clr (proc0): release bank-0 `PROC1_INTF` bit 27.
#[inline(never)]
pub fn wb_clr() {
    store(WB_CLR, BIT_B);
}
/// WN-icpr0 (proc1): clear its own pending bit of line 1 (A).
#[inline(never)]
pub fn wn_icpr0_line1() {
    store(ICPR0, LINE1);
}
/// WN-icpr0 (proc1): clear its own pending bit of line 0 (B1).
#[inline(never)]
pub fn wn_icpr0_line0() {
    store(ICPR0, LINE0);
}
/// WN-ipr1 (proc1): line 1 at priority 6. Left at the end (the line is disabled).
#[inline(never)]
pub fn wn_ipr1() {
    unsafe { (IPR1 as *mut u8).write_volatile(PRIORITY6) };
}
/// WN-iser0 (proc1): enable its own line 1.
#[inline(never)]
pub fn wn_iser0() {
    store(ISER0, LINE1);
}
/// WN-icer0 (proc1): disable its own line 1.
#[inline(never)]
pub fn wn_icer0() {
    store(ICER0, LINE1);
}
/// WV-1 (proc1): proc1's vector entry 17.
#[inline(never)]
pub fn wv_1(handler: usize) {
    unsafe { vector1_entry(1).write_volatile(handler) };
}
/// WC-icpr1 (proc1): clear its own pending bit of line 57.
#[inline(never)]
pub fn wc_icpr1() {
    store(ICPR1, LINE57);
}
/// WC-ipr57 (proc1): line 57 at priority 6. Left at the end (the line is disabled).
#[inline(never)]
pub fn wc_ipr57() {
    unsafe { (IPR57 as *mut u8).write_volatile(PRIORITY6) };
}
/// WC-iser1 (proc1): enable its own line 57. LB2 only, with the approval word.
#[inline(never)]
pub fn wc_iser1() {
    store(ISER1, LINE57);
}
/// WC-ispr1 (proc1): pend its own line 57.
#[inline(never)]
pub fn wc_ispr1() {
    store(ISPR1, LINE57);
}
/// WC-icer1 (proc1): disable its own line 57.
#[inline(never)]
pub fn wc_icer1() {
    store(ICER1, LINE57);
}
/// WV-57 (proc1): proc1's vector entry 73.
#[inline(never)]
pub fn wv_57(handler: usize) {
    unsafe { vector1_entry(57).write_volatile(handler) };
}
