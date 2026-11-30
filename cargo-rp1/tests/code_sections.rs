//! `cargo rp1 check` decodes code only: fixtures linked with the firmware's own script.
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Words of a declaration digest. `0xe841, 0x08c4` decodes as `strex`.
const DIGEST: [u32; 4] = [0x7d29_9de9, 0xb896_ff62, 0x08c4_e841, 0x4ca3_b943];
/// `movw r0, #0xbf00` and `movt r0, #0x2000`: a raw address above the image.
const RAW_ADDRESS: [u32; 4] = [0x7000_f64b, 0x0000_f2c2, 0, 0];
const LEAF: &str = "
    .section .text.leaf,\"ax\",%progbits
    .global leaf
    .type leaf,%function
    .thumb_func
leaf:
    movw ip, #0x9999
    movt ip, #0x2000
    bx ip
    .size leaf, . - leaf
";
const IMAGE: &str = "
    .syntax unified
    .thumb
    .global __stack_size0, __stack_size1, __stack_margin0, __rp1_no_slot_mask_timing
    .set __stack_size0, 1024
    .set __stack_size1, 1024
    .set __stack_margin0, 512
    .set __rp1_no_slot_mask_timing, 0
    .section .vectors.proc0,\"a\",%progbits
    .space 64
    .section .vectors.proc0.irq,\"a\",%progbits
    .global __RP1_IRQS0
__RP1_IRQS0: .word irq0
    .weak irq0
    .space 252
    .section .vectors.proc1,\"a\",%progbits
    .space 64
    .section .vectors.proc1.irq,\"a\",%progbits
    .global __RP1_IRQS1
__RP1_IRQS1: .space 256
    .section .text.rp1_reset,\"ax\",%progbits
    .global __rp1_reset0, __rp1_reset1
    .type __rp1_reset0,%function
    .thumb_func
__rp1_reset0:
__rp1_reset1:
    b __rp1_reset1
    .size __rp1_reset0, . - __rp1_reset0
";

fn run(program: impl AsRef<OsStr>, args: &[&OsStr]) -> Vec<u8> {
    let program = program.as_ref();
    let out = Command::new(program).args(args).output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}: {error}", program.display());
    out.stdout
}

/// Compiles `asm` and the read-only `data` with rustc and links with rp1-rt's script. The last
/// function diverges, as a panic path does, so nothing returns before the data.
fn link(dir: &Path, asm: &str, data: [u32; 4]) -> PathBuf {
    let [source, obj, elf] = ["fixture.rs", "fixture.o", "fixture.elf"].map(|name| dir.join(name));
    fs::write(
        &source,
        format!(
            "#![no_std]\ncore::arch::global_asm!(r#\"{IMAGE}{asm}\"#);\n\
             unsafe extern \"C\" {{ fn leaf(data: &[u32; 4]) -> !; }}\n\
             #[unsafe(no_mangle)] pub fn data() -> ! {{ unsafe {{ leaf(&{data:?}) }} }}\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("rp1-isram-auto.x"), "").unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    run(
        &rustc,
        &[
            "--edition=2024".as_ref(),
            "--crate-type=lib".as_ref(),
            "--emit=obj".as_ref(),
            "--target=thumbv7m-none-eabi".as_ref(),
            "-Cpanic=abort".as_ref(),
            "-Copt-level=2".as_ref(),
            source.as_os_str(),
            "-o".as_ref(),
            obj.as_os_str(),
        ],
    );
    let text = |args: &[&str]| {
        let args: Vec<_> = args.iter().map(OsStr::new).collect();
        String::from_utf8(run(&rustc, &args))
            .unwrap()
            .trim()
            .to_owned()
    };
    let lld = Path::new(&text(&["--print", "sysroot"]))
        .join("lib/rustlib")
        .join(text(&["--print", "host-tuple"]))
        .join("bin/rust-lld");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rp1-rt/link.x");
    run(
        lld,
        &[
            "-flavor".as_ref(),
            "gnu".as_ref(),
            "-L".as_ref(),
            dir.as_os_str(),
            "-T".as_ref(),
            script.as_os_str(),
            obj.as_os_str(),
            "-o".as_ref(),
            elf.as_os_str(),
        ],
    );
    elf
}

/// What `cargo rp1 check` does with the instructions of an image.
fn check(elf: &Path) -> cargo_rp1::Result<usize> {
    let bytes = fs::read(elf).unwrap();
    let file = object::File::parse(&*bytes).unwrap();
    cargo_rp1::check_instructions(
        elf,
        &file,
        OsStr::new("arm-none-eabi-objdump").as_ref(),
        0x2000_b000,
    )
}

fn rejected(asm: &str, data: [u32; 4]) -> String {
    let dir = tempfile::tempdir().unwrap();
    check(&link(dir.path(), asm, data)).unwrap_err().to_string()
}

#[test]
fn a_digest_is_not_decoded_as_an_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(check(&link(dir.path(), LEAF, DIGEST)).unwrap(), 0);
}

#[test]
fn read_only_data_is_not_decoded_as_an_address() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(check(&link(dir.path(), LEAF, RAW_ADDRESS)).unwrap(), 0);
}

#[test]
fn a_function_outside_executable_sections_is_rejected() {
    let hidden = format!(
        "{LEAF}
    .section .rodata.hidden,\"a\",%progbits
    .balign 4
    .type hidden,%function
    .thumb_func
hidden:
    strex r1, r0, [r2]
    bx lr
    .size hidden, . - hidden
"
    );
    assert!(rejected(&hidden, [0; 4]).contains("function hidden is in .rodata"));
}

#[test]
fn an_unreached_exclusive_is_still_rejected() {
    let dead = format!(
        "{LEAF}
    .section .text.dead,\"ax\",%progbits
    .type dead,%function
    .thumb_func
dead:
    strex r1, r0, [r2]
    bx lr
    .size dead, . - dead
"
    );
    assert!(rejected(&dead, [0; 4]).contains("strex"));
    let raw = dead.replace("strex r1, r0, [r2]", "movw r0, #0xbf00\n movt r0, #0x2000");
    assert!(rejected(&raw, [0; 4]).contains("raw shared-SRAM address 0x2000bf00"));
}

#[test]
fn executable_sections_hold_nothing_outside_a_function() {
    // Code without a sized symbol is refused, so the filter cannot hide it.
    let unsized_code = format!(
        "{LEAF}
    .section .text.dead,\"ax\",%progbits
    .thumb_func
dead:
    strex r1, r0, [r2]
    bx lr
"
    );
    assert!(rejected(&unsized_code, [0; 4]).contains("outside every function"));
    let padded = format!("{LEAF}\n.section .text.pad,\"ax\",%progbits\n.space 16\n");
    assert!(rejected(&padded, [0; 4]).contains("16 bytes"));
    let table = format!(
        "{LEAF}
    .section .text.table,\"ax\",%progbits
    .type table,%object
table:
    .word 1, 2
    .size table, . - table
"
    );
    assert!(rejected(&table, [0; 4]).contains("data symbol table"));
    // A literal pool belongs to its function.
    let dir = tempfile::tempdir().unwrap();
    let literal = LEAF.replace(
        "    bx ip\n",
        "    ldr ip, 1f\n    bx ip\n    .balign 4\n1:  .word 0x08c4e841\n",
    );
    assert_eq!(check(&link(dir.path(), &literal, [0; 4])).unwrap(), 0);
}

#[test]
fn a_vector_enters_a_function_at_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let handler = format!("{LEAF}\n.thumb_set irq0, leaf\n");
    assert_eq!(check(&link(dir.path(), &handler, [0; 4])).unwrap(), 0);

    // Instructions in read-only data have no function symbol, so no other check decodes them.
    let data = format!(
        "{LEAF}
    .section .rodata.hidden,\"a\",%progbits
    .balign 4
    .type hidden,%object
hidden:
    strex r1, r0, [r2]
    bx lr
    .size hidden, . - hidden
    .set irq0, hidden + 1
"
    );
    assert!(rejected(&data, [0; 4]).contains("proc0 vector 16 (0x2000"));
    // Inside `leaf`, in read-only data, and the start of `leaf` without the Thumb bit.
    for target in ["0x20000409", "0x20000421", "0x20000404"] {
        let elsewhere = format!("{LEAF}\n.set irq0, {target}\n");
        assert!(rejected(&elsewhere, [0; 4]).contains("is not the entry of a function"));
    }
}

#[test]
fn alignment_fill_is_not_a_call() {
    // lld fills with 0xd4d4, which reads as `bmi` to 84 bytes before it.
    let asm = format!(
        "
    .section .isram.text.root,\"ax\",%progbits
    .type root,%function
    .thumb_func
root:
    b leaf
    .size root, . - root
    .section .text.far,\"ax\",%progbits
    .type far,%function
    .thumb_func
far:
    .rept 61
    nop
    .endr
    bx lr
    .size far, . - far
{LEAF}
    .section .text.tail,\"ax\",%progbits
    .balign 4
    .type tail,%function
    .thumb_func
tail:
    bx lr
    .size tail, . - tail
"
    );
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), &asm, [0; 4]);
    let plan = cargo_rp1::isram::plan(&elf, "arm-none-eabi-objdump".as_ref()).unwrap();
    let planned: Vec<_> = plan
        .functions
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(planned, ["leaf"]);
}
