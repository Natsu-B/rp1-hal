//! The litmus roles of P2 in hand-placed assembly, so that the accesses under test are adjacent
//! instructions with every address and value already in a register (`check-roles.py` reads them
//! back from the ELF).
//!
//! Each role is `fn(&mut Ctx)`: load the context, wait `turns` turns of a two-instruction loop and
//! `fine` (0..3) single-cycle instructions (the phase), read the core's own SysTick (stamp 0,
//! a private-bus access that does not touch the shared bus), run the body, read SysTick again
//! (stamp 1) and store both stamps. Registers in the body: r1 marker, r2 CTRL, r3 PADS, r4 k,
//! r5 the pin word (FORCE or RUN), r6 the PADS value, r7 SYST_CVR, r8 flag, r9 the poll limit;
//! r10, r11, lr and (in Y bodies) r6 are free; r12 holds stamp 0.
use core::arch::global_asm;

#[repr(C)]
#[derive(Default)]
pub struct Ctx {
    pub marker: u32,
    pub flag: u32,
    pub ctrl: u32,
    pub pad: u32,
    pub cvr: u32,
    pub k: u32,
    pub word: u32,
    pub _spare: u32,
    pub pad_value: u32,
    pub limit: u32,
    pub stamp0: u32,
    pub stamp1: u32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub n: u32,
    pub turns: u32,
    pub fine: u32,
}

const _: () = assert!(core::mem::size_of::<Ctx>() == 72);

pub type Role = unsafe extern "C" fn(*mut Ctx);

#[cfg(all(target_arch = "arm", target_os = "none"))]
global_asm!(
    r#"
    .syntax unified
    .thumb
    .macro S1P_FN name
    .section .isram.text.\name,"ax",%progbits
    .p2align 2
    .global \name
    .type \name,%function
    .thumb_func
\name:
    push {{r4-r11, lr}}
    ldr r1, [r0, #0]
    ldr r8, [r0, #4]
    ldr r2, [r0, #8]
    ldr r3, [r0, #12]
    ldr r7, [r0, #16]
    ldr r4, [r0, #20]
    ldr r5, [r0, #24]
    ldr r6, [r0, #32]
    ldr r9, [r0, #36]
    ldr r10, [r0, #64]
    ldr r11, [r0, #68]
1:
    subs r10, r10, #1
    bne 1b
    @ fine (0..3): a table branch of fixed cost into a sled of single-cycle instructions. The
    @ table branch, the sled and stamp 0 are word-aligned 32-bit instructions, so every entry
    @ of the sled costs the same fetch (check-roles.py checks the alignment).
    .p2align 2
    tbb [pc, r11]
7:
    .byte (11f - 7b) / 2, (10f - 7b) / 2, (9f - 7b) / 2, (8f - 7b) / 2
8:
    mov.w r12, r12
9:
    mov.w r12, r12
10:
    mov.w r12, r12
11:
    ldr.w r12, [r7]
    .endm

    .macro S1P_END name
    ldr r10, [r7]
    str r12, [r0, #40]
    str r10, [r0, #44]
    pop {{r4-r11, pc}}
    .size \name, . - \name
    .endm

    @ The phase calibration: no body.
    S1P_FN s1p_nop
    S1P_END s1p_nop

    @ X roles (the writer).
    S1P_FN s1p_x_mp_sa
    str r4, [r1]
    dsb sy
    str r5, [r2]
    S1P_END s1p_x_mp_sa

    S1P_FN s1p_x_mp_sa_ctl
    str r4, [r1]
    str r5, [r2]
    S1P_END s1p_x_mp_sa_ctl

    S1P_FN s1p_x_mp_sa_swap
    str r5, [r2]
    str r4, [r1]
    S1P_END s1p_x_mp_sa_swap

    S1P_FN s1p_x_mp_as
    str r6, [r3]
    str r5, [r2]
    ldr r10, [r2]
    str r4, [r1]
    S1P_END s1p_x_mp_as

    S1P_FN s1p_x_mp_as_ctl
    str r6, [r3]
    str r5, [r2]
    str r4, [r1]
    S1P_END s1p_x_mp_as_ctl

    S1P_FN s1p_x_mp_as_dsb
    str r6, [r3]
    str r5, [r2]
    dsb sy
    str r4, [r1]
    S1P_END s1p_x_mp_as_dsb

    S1P_FN s1p_x_mp_as_swap
    str r4, [r1]
    str r6, [r3]
    str r5, [r2]
    S1P_END s1p_x_mp_as_swap

    @ The gate's FORCE order (gate.rs force): CTRL, PADS, readback of CTRL.
    S1P_FN s1p_x_mp_af
    str r5, [r2]
    str r6, [r3]
    ldr r10, [r2]
    str r4, [r1]
    S1P_END s1p_x_mp_af

    S1P_FN s1p_x_mp_af_ctl
    str r5, [r2]
    str r6, [r3]
    str r4, [r1]
    S1P_END s1p_x_mp_af_ctl

    S1P_FN s1p_x_mp_af_swap
    str r4, [r1]
    str r5, [r2]
    str r6, [r3]
    S1P_END s1p_x_mp_af_swap

    @ R (t1-t4) and its detectors: X keeps the barrier and records its readback.
    @ Information only: the reversed order with a gap of 16 or 64 turns between the stores.
    S1P_FN s1p_x_mp_sa_swap_g16
    str r5, [r2]
    mov r11, #16
6:
    subs r11, r11, #1
    bne 6b
    str r4, [r1]
    S1P_END s1p_x_mp_sa_swap_g16

    S1P_FN s1p_x_mp_sa_swap_g64
    str r5, [r2]
    mov r11, #64
6:
    subs r11, r11, #1
    bne 6b
    str r4, [r1]
    S1P_END s1p_x_mp_sa_swap_g64

    S1P_FN s1p_x_mp_af_swap_g16
    str r4, [r1]
    mov r11, #16
6:
    subs r11, r11, #1
    bne 6b
    str r5, [r2]
    str r6, [r3]
    S1P_END s1p_x_mp_af_swap_g16

    S1P_FN s1p_x_mp_af_swap_g64
    str r4, [r1]
    mov r11, #64
6:
    subs r11, r11, #1
    bne 6b
    str r5, [r2]
    str r6, [r3]
    S1P_END s1p_x_mp_af_swap_g64

    S1P_FN s1p_x_r
    str r4, [r1]
    dsb sy
    str r5, [r2]
    ldr r10, [r2]
    str r10, [r0, #48]
    S1P_END s1p_x_r

    S1P_FN s1p_x_r_ctl
    str r4, [r1]
    str r5, [r2]
    S1P_END s1p_x_r_ctl

    S1P_FN s1p_x_ev
    str r4, [r1]
    dsb sy
    str r5, [r2]
    ldr r10, [r2]
    str r4, [r8]
    dsb sy
    sev
    S1P_END s1p_x_ev

    S1P_FN s1p_x_ev_ctl
    str r4, [r1]
    str r5, [r2]
    str r4, [r8]
    sev
    S1P_END s1p_x_ev_ctl

    S1P_FN s1p_x_ev_swap
    str r4, [r8]
    sev
    str r4, [r1]
    str r5, [r2]
    S1P_END s1p_x_ev_swap

    @ Y roles (the observer). Every poll reads all the words, adjacent; the comparison follows.
    @ a = the polled word, b and c = the others, n = the polls that did not match.
    S1P_FN s1p_y_mp_sa
    mov r11, #0
4:
    ldr r10, [r2]
    ldr lr, [r1]
    cmp r10, r5
    beq 5f
    adds r11, r11, #1
    cmp r11, r9
    blo 4b
5:
    str r10, [r0, #48]
    str lr, [r0, #52]
    str r11, [r0, #60]
    S1P_END s1p_y_mp_sa

    S1P_FN s1p_y_mp_as
    mov r11, #0
4:
    ldr r10, [r1]
    ldr lr, [r2]
    ldr r6, [r3]
    cmp r10, r4
    beq 5f
    adds r11, r11, #1
    cmp r11, r9
    blo 4b
5:
    str r10, [r0, #48]
    str lr, [r0, #52]
    str r6, [r0, #56]
    str r11, [r0, #60]
    S1P_END s1p_y_mp_as

    @ The AF observer reads in the reverse of the FORCE order: marker, PADS (stored last), CTRL.
    S1P_FN s1p_y_mp_af
    mov r11, #0
4:
    ldr r10, [r1]
    ldr r6, [r3]
    ldr lr, [r2]
    cmp r10, r4
    beq 5f
    adds r11, r11, #1
    cmp r11, r9
    blo 4b
5:
    str r10, [r0, #48]
    str lr, [r0, #52]
    str r6, [r0, #56]
    str r11, [r0, #60]
    S1P_END s1p_y_mp_af

    S1P_FN s1p_y_r
    str r5, [r2]
    ldr r10, [r2]
    dsb sy
    ldr lr, [r1]
    str r10, [r0, #48]
    str lr, [r0, #52]
    S1P_END s1p_y_r

    S1P_FN s1p_y_r_ctl
    str r5, [r2]
    ldr lr, [r1]
    str lr, [r0, #52]
    S1P_END s1p_y_r_ctl

    S1P_FN s1p_y_r_swap
    ldr lr, [r1]
    str r5, [r2]
    ldr r10, [r2]
    str r10, [r0, #48]
    str lr, [r0, #52]
    S1P_END s1p_y_r_swap

    @ Information only: the R detector with a 64-turn gap (the logic of the classification).
    S1P_FN s1p_y_r_swap_gap
    ldr lr, [r1]
    mov r11, #64
6:
    subs r11, r11, #1
    bne 6b
    str r5, [r2]
    ldr r10, [r2]
    str r10, [r0, #48]
    str lr, [r0, #52]
    S1P_END s1p_y_r_swap_gap

    S1P_FN s1p_y_r_swap_g16
    ldr lr, [r1]
    mov r11, #16
6:
    subs r11, r11, #1
    bne 6b
    str r5, [r2]
    ldr r10, [r2]
    str r10, [r0, #48]
    str lr, [r0, #52]
    S1P_END s1p_y_r_swap_g16

    S1P_FN s1p_y_ev
    mov r11, #0
4:
    ldr r10, [r8]
    ldr lr, [r2]
    ldr r6, [r1]
    cmp r10, r4
    beq 5f
    adds r11, r11, #1
    cmp r11, r9
    bhs 5f
    wfe
    b 4b
5:
    str r10, [r0, #48]
    str lr, [r0, #52]
    str r6, [r0, #56]
    str r11, [r0, #60]
    S1P_END s1p_y_ev

    @ S1P_LAT in ISRAM: each sequence between two reads of SYST_CVR, after a DSB (outside the
    @ measured span). r0 = out[8], r1 = this core's marker, r2 = CTRL12, r3 = PADS12.
    .section .isram.text.s1lat_measure,"ax",%progbits
    .p2align 2
    .global s1lat_measure
    .type s1lat_measure,%function
    .thumb_func
s1lat_measure:
    push {{r4-r8, lr}}
    ldr r7, =0xe000e018
    mov r6, #0x56
    ldr r8, [r1]
    dsb sy
    ldr r4, [r7]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #0]
    dsb sy
    ldr r4, [r7]
    ldr r12, [r2]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #4]
    dsb sy
    ldr r4, [r7]
    str r6, [r3]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #8]
    dsb sy
    ldr r4, [r7]
    str r6, [r3]
    ldr r12, [r3]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #12]
    dsb sy
    ldr r4, [r7]
    ldr r12, [r1]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #16]
    dsb sy
    ldr r4, [r7]
    str r6, [r3]
    ldr r12, [r1]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #20]
    dsb sy
    ldr r4, [r7]
    ldr r12, [r2]
    ldr r12, [r1]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #24]
    dsb sy
    ldr r4, [r7]
    str r8, [r1]
    ldr r12, [r1]
    ldr r5, [r7]
    sub r4, r4, r5
    str r4, [r0, #28]
    pop {{r4-r8, pc}}
    .ltorg
    .size s1lat_measure, . - s1lat_measure
"#
);

#[cfg(all(target_arch = "arm", target_os = "none"))]
unsafe extern "C" {
    /// The eight `S1P_LAT` sequences (see `order::latency`), stamp differences in cycles.
    pub fn s1lat_measure(out: *mut [u32; 8], marker: u32);
    pub fn s1p_nop(ctx: *mut Ctx);
    pub fn s1p_x_mp_sa(ctx: *mut Ctx);
    pub fn s1p_x_mp_sa_ctl(ctx: *mut Ctx);
    pub fn s1p_x_mp_sa_swap(ctx: *mut Ctx);
    pub fn s1p_x_mp_as(ctx: *mut Ctx);
    pub fn s1p_x_mp_as_ctl(ctx: *mut Ctx);
    pub fn s1p_x_mp_as_dsb(ctx: *mut Ctx);
    pub fn s1p_x_mp_as_swap(ctx: *mut Ctx);
    pub fn s1p_x_mp_af(ctx: *mut Ctx);
    pub fn s1p_x_mp_af_ctl(ctx: *mut Ctx);
    pub fn s1p_x_mp_af_swap(ctx: *mut Ctx);
    pub fn s1p_x_r(ctx: *mut Ctx);
    pub fn s1p_x_r_ctl(ctx: *mut Ctx);
    pub fn s1p_x_ev(ctx: *mut Ctx);
    pub fn s1p_x_ev_ctl(ctx: *mut Ctx);
    pub fn s1p_x_ev_swap(ctx: *mut Ctx);
    pub fn s1p_y_mp_sa(ctx: *mut Ctx);
    pub fn s1p_y_mp_as(ctx: *mut Ctx);
    pub fn s1p_y_mp_af(ctx: *mut Ctx);
    pub fn s1p_y_r(ctx: *mut Ctx);
    pub fn s1p_y_r_ctl(ctx: *mut Ctx);
    pub fn s1p_y_r_swap(ctx: *mut Ctx);
    pub fn s1p_y_r_swap_gap(ctx: *mut Ctx);
    pub fn s1p_x_mp_sa_swap_g16(ctx: *mut Ctx);
    pub fn s1p_x_mp_sa_swap_g64(ctx: *mut Ctx);
    pub fn s1p_x_mp_af_swap_g16(ctx: *mut Ctx);
    pub fn s1p_x_mp_af_swap_g64(ctx: *mut Ctx);
    pub fn s1p_y_r_swap_g16(ctx: *mut Ctx);
    pub fn s1p_y_ev(ctx: *mut Ctx);
}

/// Host builds have no roles; nothing calls them there.
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
mod host {
    use super::Ctx;
    macro_rules! none {
        ($($name:ident),*) => { $(pub unsafe extern "C" fn $name(_: *mut Ctx) {})* };
    }
    none!(
        s1p_nop,
        s1p_x_mp_sa,
        s1p_x_mp_sa_ctl,
        s1p_x_mp_sa_swap,
        s1p_x_mp_as,
        s1p_x_mp_as_ctl,
        s1p_x_mp_as_dsb,
        s1p_x_mp_as_swap,
        s1p_x_mp_af,
        s1p_x_mp_af_ctl,
        s1p_x_mp_af_swap,
        s1p_x_r,
        s1p_x_r_ctl,
        s1p_x_ev,
        s1p_x_ev_ctl,
        s1p_x_ev_swap,
        s1p_y_mp_sa,
        s1p_y_mp_as,
        s1p_y_r,
        s1p_y_r_ctl,
        s1p_y_r_swap,
        s1p_y_r_swap_gap,
        s1p_x_mp_sa_swap_g16,
        s1p_x_mp_sa_swap_g64,
        s1p_x_mp_af_swap_g16,
        s1p_x_mp_af_swap_g64,
        s1p_y_r_swap_g16,
        s1p_y_mp_af,
        s1p_y_ev
    );
    pub unsafe extern "C" fn s1lat_measure(_: *mut [u32; 8], _: u32) {}
}
#[cfg(not(all(target_arch = "arm", target_os = "none")))]
pub use host::*;
