//! `cargo rp1 check` decodes code only: fixtures linked with the firmware's own script.
use object::{Object, ObjectSection, ObjectSymbol};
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
    movt ip, #0x1000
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
    .word 0x10004000, __rp1_reset0
    .rept 14
    .word __rp1_reset0
    .endr
    .section .vectors.proc1,\"a\",%progbits
    .word 0x10004000, __rp1_reset1
    .rept 14
    .word __rp1_reset0
    .endr
    .section .vectors.proc1.irq,\"a\",%progbits
    .global __RP1_IRQS1
__RP1_IRQS1:
    .rept 64
    .word __rp1_default_irq
    .endr
    .section .text.rp1_reset,\"ax\",%progbits
    .global __rp1_reset0, __rp1_reset1, __rp1_default_irq
    .type __rp1_reset0,%function
    .thumb_func
__rp1_reset0:
    b __rp1_reset0
    .size __rp1_reset0, . - __rp1_reset0
    .thumb_set __rp1_reset1, __rp1_reset0
    .thumb_set __rp1_default_irq, __rp1_reset0

    .section .note.rp1,\"a\",%note
    .incbin \"@NOTE@\"
    .section .rp1.dtbo,\"a\",%progbits
    .byte 0xd0, 0x0d, 0xfe, 0xed, 0, 0, 0, 72, 0, 0, 0, 56, 0, 0, 0, 72
    .byte 0, 0, 0, 40, 0, 0, 0, 17, 0, 0, 0, 16, 0, 0, 0, 0
    .byte 0, 0, 0, 0, 0, 0, 0, 16
    .space 16
    .byte 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 9
";
const IRQS0: &str = "
    .section .vectors.proc0.irq,\"a\",%progbits
    .global __RP1_IRQS0
    .ifndef irq0
    .thumb_set irq0, __rp1_default_irq
    .endif
__RP1_IRQS0: .word irq0
    .rept 63
    .word __rp1_default_irq
    .endr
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
    let note = dir.join("note");
    let declaration = toml::from_str("").unwrap();
    let descriptor =
        rp1_build::wire::descriptor("fixture", "0.1.0", &declaration, [0; 32], [0; 20]).unwrap();
    fs::write(&note, rp1_build::wire::elf_note(&descriptor)).unwrap();
    let image = IMAGE.replace("@NOTE@", note.to_str().unwrap());
    fs::write(
        &source,
        format!(
            "#![no_std]\ncore::arch::global_asm!(r#\"{image}{asm}{IRQS0}\"#);\n\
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
        &file,
        OsStr::new("arm-none-eabi-objdump").as_ref(),
        0x2000_b000,
        false,
    )
    .map(|(exclusives, _, _)| exclusives)
}

fn check_image(elf: &Path) -> cargo_rp1::Result<cargo_rp1::Report> {
    cargo_rp1::check(&fs::read(elf)?, "arm-none-eabi-objdump".as_ref())
}

fn put_word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn read_word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn symbol_offset(bytes: &[u8], name: &str) -> usize {
    let file = object::File::parse(bytes).unwrap();
    let symbol = file.symbols().find(|s| s.name() == Ok(name)).unwrap();
    let (start, _) = file
        .section_by_name(".symtab")
        .unwrap()
        .file_range()
        .unwrap();
    start as usize + symbol.index().0 * 16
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
fn an_exclusive_uses_the_shifted_address() {
    let dir = tempfile::tempdir().unwrap();
    let asm = LEAF.replace(
        "    movw ip, #0x9999\n    movt ip, #0x1000\n    bx ip",
        "    movw r1, #0x2000\n    movt r1, #0x1000\n    lsr.w r2, r1, #2\n    ldrex r0, [r2]\n    clrex\n    bx lr",
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    let error = check_image(&elf).unwrap_err().to_string();
    let shifted = 0x1000_2000u32 >> 2;
    assert!(
        error.contains("cannot be proven to target private DSRAM")
            && error.contains(&format!("target=Some({shifted})")),
        "{error}"
    );

    // Shifting this constant produces the start of private DSRAM.
    let private = asm
        .replace("#0x2000", "#0x8000")
        .replace("#0x1000", "#0x4000");
    let elf = link(dir.path(), &private, [0; 4]);
    assert_eq!(check_image(&elf).unwrap().exclusive_instructions, 1);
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
fn proc1_reset_requires_a_handler() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    let mut bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let (start, _) = file
        .section_by_name(".vectors")
        .unwrap()
        .file_range()
        .unwrap();
    let table = start as usize + 512;
    put_word(&mut bytes, table + 7 * 4, 0);
    fs::write(&elf, &bytes).unwrap();
    assert_eq!(check(&elf).unwrap(), 0);
    put_word(&mut bytes, table + 4, 0);
    fs::write(&elf, &bytes).unwrap();
    let error = check(&elf).unwrap_err().to_string();
    assert!(error.contains("proc1 vector 1"), "{error}");
}

#[test]
fn each_reset_vector_is_its_cores_boot_stub() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    check_image(&elf).unwrap();
    let original = fs::read(&elf).unwrap();
    let file = object::File::parse(original.as_slice()).unwrap();
    let (vectors, _) = file
        .section_by_name(".vectors")
        .unwrap()
        .file_range()
        .unwrap();
    let leaf = file
        .symbols()
        .find(|s| s.name() == Ok("leaf"))
        .unwrap()
        .address() as u32
        | 1;
    // proc1's reset vector at another decoded function.
    let mut bytes = original.clone();
    put_word(&mut bytes, vectors as usize + 512 + 4, leaf);
    fs::write(&elf, &bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(
        error.contains("proc1 reset vector is not __rp1_reset1"),
        "{error}"
    );
    // The stub symbol keeps its `.boot` section index but names a function outside it.
    let mut bytes = original.clone();
    put_word(
        &mut bytes,
        symbol_offset(&original, "__rp1_reset0") + 4,
        leaf,
    );
    fs::write(&elf, &bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(error.contains("missing __rp1_reset0 in .boot"), "{error}");
    // The same with a zero-sized symbol and the vector moved along: no extent check sees it.
    let mut bytes = original.clone();
    let reset1 = symbol_offset(&original, "__rp1_reset1");
    put_word(&mut bytes, reset1 + 4, leaf);
    put_word(&mut bytes, reset1 + 8, 0);
    put_word(&mut bytes, vectors as usize + 512 + 4, leaf);
    fs::write(&elf, &bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(error.contains("missing __rp1_reset1 in .boot"), "{error}");
}

#[test]
fn the_embedded_overlay_must_parse_as_an_fdt() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    let mut bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let (start, len) = file
        .section_by_name(".rp1.dtbo")
        .unwrap()
        .file_range()
        .unwrap();
    // The magic stays; the total size claims one byte more than the section holds.
    let at = start as usize + 4;
    bytes[at..at + 4].copy_from_slice(&(len as u32 + 1).to_be_bytes());
    fs::write(&elf, &bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(error.contains("invalid embedded overlay"), "{error}");
}

#[test]
fn a_vector_requires_a_decoded_instruction_at_the_function_entry() {
    let asm = format!(
        "{LEAF}
    .section .text.table,\"ax\",%progbits
    .type table,%function
    .thumb_func
table:
    .word 0x12345678
    bx lr
    .size table, . - table
    .thumb_set irq0, table
"
    );
    assert!(rejected(&asm, [0; 4]).contains("proc0 vector 16"));
}

#[test]
fn a_function_symbol_must_fit_its_section() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!("{LEAF}\n.global bad_leaf\n.thumb_set bad_leaf, leaf\n");
    let elf = link(dir.path(), &asm, [0; 4]);
    let original = fs::read(&elf).unwrap();
    let offset = symbol_offset(&original, "bad_leaf");
    for (field, value) in [(4, 0x2000_1001), (8, 0x1000)] {
        let mut bytes = original.clone();
        put_word(&mut bytes, offset + field, value);
        fs::write(&elf, bytes).unwrap();
        let error = check(&elf).unwrap_err().to_string();
        assert!(
            error.contains("function bad_leaf") && error.contains(".text"),
            "{error}"
        );
    }
}

#[test]
fn a_defined_function_symbol_requires_a_section() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!("{LEAF}\n.global bad_leaf\n.thumb_set bad_leaf, leaf\n");
    let elf = link(dir.path(), &asm, [0; 4]);
    check_image(&elf).unwrap();
    let original = fs::read(&elf).unwrap();
    let offset = symbol_offset(&original, "bad_leaf");
    let section_count = u16::from_le_bytes(original[48..50].try_into().unwrap());
    for index in [object::elf::SHN_ABS, section_count] {
        let mut bytes = original.clone();
        put_word(&mut bytes, offset + 4, 0x2000_1001);
        bytes[offset + 14..offset + 16].copy_from_slice(&index.to_le_bytes());
        fs::write(&elf, bytes).unwrap();
        let error = check_image(&elf).unwrap_err().to_string();
        assert!(
            error.contains("function bad_leaf has no section"),
            "{error}"
        );
    }
}

#[test]
fn a_removed_isram_load_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!(
        "{LEAF}
    .section .isram.text.start,\"ax\",%progbits
    .type start,%function
    .thumb_func
start:
    bx lr
    .size start, . - start
"
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    assert_eq!(check_image(&elf).unwrap().isram_bytes, 4);
    let mut bytes = fs::read(&elf).unwrap();
    let phoff = read_word(&bytes, 28) as usize;
    let phnum = u16::from_le_bytes(bytes[44..46].try_into().unwrap());
    let header = (0..usize::from(phnum))
        .map(|i| phoff + i * 32)
        .find(|&h| read_word(&bytes, h) == 1 && read_word(&bytes, h + 8) == 0x1000_0000)
        .unwrap();
    put_word(&mut bytes, header, 0);
    fs::write(&elf, bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(
        error.contains(".isram") && error.contains("PT_LOAD"),
        "{error}"
    );
}

#[test]
fn extended_program_header_numbering_is_rejected() {
    // PN_XNUM moves the count to section 0's sh_info. The loader reads the literal e_phnum, so
    // the checker must not see segments through the extended count.
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    check_image(&elf).unwrap();
    let mut bytes = fs::read(&elf).unwrap();
    let phnum = u16::from_le_bytes(bytes[44..46].try_into().unwrap());
    let shoff = read_word(&bytes, 32) as usize;
    put_word(&mut bytes, shoff + 28, u32::from(phnum));
    bytes[44..46].copy_from_slice(&object::elf::PN_XNUM.to_le_bytes());
    // `object` still resolves every segment through section 0.
    let file = object::read::elf::ElfFile32::<object::Endianness>::parse(&*bytes).unwrap();
    assert_eq!(file.elf_program_headers().len(), usize::from(phnum));
    fs::write(&elf, bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(error.contains("PN_XNUM"), "{error}");
}

#[test]
fn a_budget_checks_the_firmware_note_identity() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    let report = check_image(&elf).unwrap();
    let path = dir.path().join("budgets.toml");
    let budget = |package: &str, digit: &str| {
        let digest = digit.repeat(64);
        fs::write(
            &path,
            format!(
                "[fixture]\npackage='{package}'\ndeclaration_sha256='{digest}'\n\
                 image=2048\nisram=1024\ndsram=2048\nlink_page=1024\nowns=[]"
            ),
        )
        .unwrap();
        cargo_rp1::budget::Budget::read(&path, "fixture").unwrap()
    };
    assert!(budget("fixture", "0").check(&report).is_ok());
    let error = budget("smaller", "0").check(&report).unwrap_err();
    assert!(error.to_string().contains("NOTE names package fixture"));
    let error = budget("fixture", "1").check(&report).unwrap_err();
    assert!(error.to_string().contains("NOTE declaration SHA-256"));
}

/// The predicated move makes r5 private only when it runs.
const PREDICATED: &str = "
    .section .text.predicated,\"ax\",%progbits
    .global predicated
    .type predicated,%function
    .thumb_func
predicated:
    movw r6, #0x20d8
    movt r6, #0x1000
    ldr r5, [r0]
    cmp r0, #0
    it ne
    movne r5, r6
    ldrex r1, [r5]
    bx lr
    .size predicated, . - predicated
";

/// The check of an image refuses a listing that prints an IT slot without its condition, as
/// the text check does: read as unconditional, the move would prove the exclusive.
#[test]
fn the_image_check_refuses_an_it_slot_without_a_condition() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), &format!("{LEAF}{PREDICATED}"), DIGEST);
    let error = check(&elf).unwrap_err().to_string();
    assert!(error.contains("exclusive at"), "{error}");
    // A disassembler that drops the condition of the IT slot.
    let objdump = dir.path().join("objdump");
    fs::write(
        &objdump,
        "#!/bin/sh\narm-none-eabi-objdump \"$@\" | sed 's/\\tmovne\\t/\\tmov\\t/'\n",
    )
    .unwrap();
    fs::set_permissions(&objdump, fs::Permissions::from_mode(0o755)).unwrap();
    let bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(&*bytes).unwrap();
    let error = cargo_rp1::check_instructions(&file, &objdump, 0x2000_b000, false)
        .map(|(exclusives, _, _)| exclusives)
        .unwrap_err()
        .to_string();
    assert!(error.contains("IT block at"), "{error}");
}

/// `callee` proves its exclusive on its own path; `caller` makes CALL.
const CALLS: &str = "
    .section .text.calls,\"ax\",%progbits
    .balign 4
    .type callee,%function
    .thumb_func
callee:
    movw r5, #0x20d8
    movt r5, #0x1000
    ldrex r0, [r5]
    b.n 1f
    nop
    .balign 4
2:
    .word 0xe8551f00
1:
inner:
    bx lr
    .size callee, . - callee
3:
    .short 0xd4d4
    .balign 4, 0xd4
    .type caller,%function
    .thumb_func
caller:
    CALL
    bx lr
    .size caller, . - caller
";

/// A direct call in an image enters a decoded instruction at the start of a function symbol,
/// or code outside the image; anything else runs bytes on a path the proof does not follow.
#[test]
fn a_call_in_an_image_enters_a_function_entry() {
    let checked = |call: &str| {
        let dir = tempfile::tempdir().unwrap();
        let asm = format!("{LEAF}{}", CALLS.replace("CALL", call));
        check(&link(dir.path(), &asm, [0; 4]))
    };
    assert_eq!(checked("bl callee").unwrap(), 1);
    // `bl` 1 MiB ahead, past every section of the image.
    assert_eq!(checked(".inst.w 0xf100f800").unwrap(), 1);
    for (target, place) in [
        // A local label: objdump prints a heading there, but no function starts at it.
        ("inner", "a local label"),
        ("callee+2", "the second halfword of movw"),
        ("2b", "data inside a function"),
        ("3b", "alignment fill"),
    ] {
        let error = checked(&format!("bl {target}")).unwrap_err().to_string();
        assert!(
            error.contains("which is not a function entry"),
            "{place}: {error}"
        );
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
    let objdump = OsStr::new("arm-none-eabi-objdump");
    let plan = || cargo_rp1::isram::plan(&elf, objdump.as_ref());

    let mut bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let leaf = file.symbols().find(|s| s.name() == Ok("leaf")).unwrap();
    let start = (leaf.address() & !1) as u32;
    let end = start + leaf.size() as u32;
    let section = file
        .section_by_index(leaf.section_index().unwrap())
        .unwrap();
    let (offset, _) = section.file_range().unwrap();
    let gap = (offset + u64::from(end) - section.address()) as usize;
    assert_eq!(&bytes[gap..gap + 2], &[0xd4, 0xd4]);
    for (name, value) in [
        ("__rp1_resident_text", start),
        ("__rp1_resident_text_end", end),
    ] {
        let offset = symbol_offset(&bytes, name);
        put_word(&mut bytes, offset + 4, value);
    }
    fs::write(&elf, &bytes).unwrap();
    let dump = run(
        objdump,
        &[
            "-d".as_ref(),
            "--no-show-raw-insn".as_ref(),
            elf.as_os_str(),
        ],
    );
    assert!(
        cargo_rp1::isram::call_graph(std::str::from_utf8(&dump).unwrap())["leaf"].contains("far")
    );
    let plan_result = plan().unwrap();
    let planned: Vec<_> = plan_result
        .functions
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(planned, ["leaf"]);
    let resident = check_image(&elf).unwrap().resident.unwrap();
    assert!(resident.functions.contains("leaf"));
    assert!(resident.calls_out.is_empty(), "{resident:?}");
    assert!(resident.reached.is_empty(), "{resident:?}");

    // A real branch placed in the gap is executable code outside any function.
    bytes[gap..gap + 2].copy_from_slice(&0xe000u16.to_le_bytes());
    fs::write(&elf, bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(error.contains("outside every function"), "{error}");
    let error = plan().unwrap_err().to_string();
    assert!(error.contains("outside every function"), "{error}");
}

#[test]
fn startup_ranges_match_empty_and_missing_sections() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    check_image(&elf).unwrap();
    let original = fs::read(&elf).unwrap();
    let file = object::File::parse(original.as_slice()).unwrap();
    let headers = read_word(&original, 32) as usize;
    for (name, end) in [
        (".isram", "__eisram"),
        (".data", "__edata"),
        (".bss", "__ebss"),
    ] {
        let section = file.section_by_name(name).unwrap();
        assert_eq!(section.size(), 0);
        let offset = symbol_offset(&original, end) + 4;
        for missing in [false, true] {
            let mut bytes = original.clone();
            put_word(&mut bytes, offset, read_word(&original, offset) + 4);
            if missing {
                put_word(&mut bytes, headers + section.index().0 * 40, 0);
            }
            fs::write(&elf, bytes).unwrap();
            let error = check_image(&elf).unwrap_err().to_string();
            assert!(error.contains(name) && error.contains("startup"), "{error}");
        }
    }
}

#[test]
fn startup_ranges_have_no_partial_word() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!(
        "{LEAF}
    .section .isram.text.start,\"ax\",%progbits
    .type start,%function
    .thumb_func
start:
    bx lr
    .size start, . - start
    .section .data.fixture,\"aw\",%progbits
    .word 1, 2
    .section .bss.fixture,\"aw\",%nobits
    .space 8
"
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    check_image(&elf).unwrap();
    let original = fs::read(&elf).unwrap();
    let file = object::File::parse(original.as_slice()).unwrap();
    let headers = read_word(&original, 32) as usize;
    for (name, end) in [
        (".isram", "__eisram"),
        (".data", "__edata"),
        (".bss", "__ebss"),
    ] {
        let section = file.section_by_name(name).unwrap();
        let offset = symbol_offset(&original, end) + 4;
        let mut bytes = original.clone();
        let size = section.size() as u32 - 1;
        put_word(&mut bytes, headers + section.index().0 * 40 + 20, size);
        put_word(&mut bytes, offset, section.address() as u32 + size);
        fs::write(&elf, bytes).unwrap();
        let error = check_image(&elf).unwrap_err().to_string();
        assert!(error.contains(name) && error.contains("4-byte"), "{error}");
    }
}

#[test]
fn startup_uses_the_checked_vector_tables() {
    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    check_image(&elf).unwrap();
    let original = fs::read(&elf).unwrap();
    for (symbol, wrong) in [("__vectors0", 0x2000_0200), ("__vectors1", 0x2000_0000)] {
        let offset = symbol_offset(&original, symbol) + 4;
        let mut bytes = original.clone();
        put_word(&mut bytes, offset, wrong);
        fs::write(&elf, bytes).unwrap();
        let error = check_image(&elf).unwrap_err().to_string();
        assert!(error.contains(symbol), "{error}");
    }
}

#[test]
fn platform_irqs_use_their_own_slots() {
    let dir = tempfile::tempdir().unwrap();
    let leaf = |name: &str| LEAF.replace("leaf", name);
    let asm = format!(
        "{LEAF}{}{}",
        leaf("__rp1_p0_PCIE_OUT"),
        leaf("__rp1_p0_PROC_MISC")
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    let mut bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let (start, _) = file
        .section_by_name(".vectors")
        .unwrap()
        .file_range()
        .unwrap();
    let slots = [53, 57].map(|irq| start as usize + (16 + irq) * 4);
    let handlers = ["__rp1_p0_PCIE_OUT", "__rp1_p0_PROC_MISC"]
        .map(|name| read_word(&bytes, symbol_offset(&bytes, name) + 4));
    for (slot, handler) in slots.into_iter().zip(handlers) {
        put_word(&mut bytes, slot, handler);
    }
    fs::write(&elf, &bytes).unwrap();
    check_image(&elf).unwrap();
    for (slot, handler) in slots.into_iter().zip(handlers.into_iter().rev()) {
        put_word(&mut bytes, slot, handler);
    }
    fs::write(&elf, &bytes).unwrap();
    let error = check_image(&elf).unwrap_err().to_string();
    assert!(
        error.contains("proc0 platform vectors") && error.contains("IRQ53"),
        "{error}"
    );
}

#[test]
fn a_vector_rejects_an_undefined_instruction_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!(
        "{}\n.thumb_set irq0, leaf\n",
        LEAF.replace("movw ip, #0x9999", ".inst.w 0xffffffff")
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    let path = elf.as_os_str();
    let dump = run(
        "arm-none-eabi-objdump",
        &["-d".as_ref(), "--no-show-raw-insn".as_ref(), path],
    );
    assert!(
        String::from_utf8(dump)
            .unwrap()
            .contains("@ <UNDEFINED> instruction")
    );
    let error = check(&elf).unwrap_err().to_string();
    assert!(error.contains("proc0 vector 16"), "{error}");
}

#[test]
fn a_vector_accepts_zero_encoded_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let asm = format!(
        "{}\n.thumb_set irq0, leaf\n",
        LEAF.replace("movw ip, #0x9999", ".rept 8\n .inst.n 0x0000\n .endr")
    );
    assert_eq!(check(&link(dir.path(), &asm, [0; 4])).unwrap(), 0);
}

#[test]
#[cfg(unix)]
fn a_bundle_uses_the_checked_snapshot() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let elf = link(dir.path(), LEAF, [0; 4]);
    let original = fs::read(&elf).unwrap();
    let objdump = dir.path().join("objdump");
    let kernel = dir.path().join("Image");
    let mut image = vec![0; 5000];
    image[56..60].copy_from_slice(b"ARM\x64");
    fs::write(&kernel, image).unwrap();

    for (replace_before_dump, script) in [
        (
            true,
            "printf 'replaced' > fixture.elf\nexec arm-none-eabi-objdump \"$@\"",
        ),
        (
            false,
            "arm-none-eabi-objdump \"$@\" || exit $?\nprintf 'replaced' > fixture.elf",
        ),
    ] {
        fs::write(&elf, &original).unwrap();
        fs::write(&objdump, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&objdump, fs::Permissions::from_mode(0o700)).unwrap();
        let out = dir.path().join(if replace_before_dump {
            "before"
        } else {
            "after"
        });
        let result = Command::new(env!("CARGO_BIN_EXE_cargo-rp1"))
            .args(["bundle", "fixture.elf", "--kernel", "Image", "--out"])
            .arg(&out)
            .current_dir(dir.path())
            .env("RP1_OBJDUMP", &objdump)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&elf).unwrap(), b"replaced");
        assert_eq!(fs::read(out.join("rp1.elf")).unwrap(), original);
        let bundle = fs::read(out.join(cargo_rp1::boot::BUNDLE)).unwrap();
        use rp1_proto::bundle::{Bundle, FIRMWARE};
        let bundle = Bundle::parse(&bundle).unwrap();
        assert_eq!(bundle.data(&bundle.get(FIRMWARE).unwrap()), original);
    }
}

/// The safety rules through the ELF: symbols, sections and the bytes of `.shared`.
#[test]
fn the_safety_outputs_of_a_linked_image_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let handler = |core: u32, literal: &str| {
        format!(
            "
    .section .isram.rp1_resident.tick{core},\"ax\",%progbits
    .balign 4
    .global __rp1_p{core}_SysTick
    .type __rp1_p{core}_SysTick,%function
    .thumb_func
__rp1_p{core}_SysTick:
    ldr r0, 1f
    bx lr
    .balign 4
1:  .word {literal}
    .size __rp1_p{core}_SysTick, . - __rp1_p{core}_SysTick
"
        )
    };
    let table = "\"app::rp1::safety::TABLE\"";
    let rows = "\"app::rp1::safety::OUTPUTS\"";
    let asm = format!(
        "{LEAF}{}{}
    .section .shared.rp1_resident.table,\"aw\",%progbits
    .balign 4
    .type {table},%object
{table}: .word 0x56050d00, {rows}, 1
    .size {table}, . - {table}
    .type {rows},%object
{rows}: .word 0x630c
    .size {rows}, . - {rows}
    .section .rodata.other,\"a\",%progbits
    .balign 4
    .type \"app::CONST\",%object
\"app::CONST\": .word 1
    .size \"app::CONST\", . - \"app::CONST\"
",
        handler(0, table),
        handler(1, rows)
    );
    let elf = link(dir.path(), &asm, [0; 4]);
    let mut bytes = fs::read(&elf).unwrap();
    let file = object::File::parse(&*bytes).unwrap();
    let address = |name: &str| {
        let symbol = file.symbols().find(|s| s.name() == Ok(name)).unwrap();
        symbol.address() as u32
    };
    let offset = |section: &str, address: u32| {
        let section = file.section_by_name(section).unwrap();
        let (start, _) = section.file_range().unwrap();
        (start + u64::from(address) - section.address()) as usize
    };
    let vectors = [0, 1].map(|core: u32| {
        (
            offset(".vectors", 0x2000_0000 + core * 512 + 15 * 4),
            address(&format!("__rp1_p{core}_SysTick")) | 1,
        )
    });
    let pointer = offset(".shared", address("app::rp1::safety::TABLE") + 4);
    let literal = offset(".isram", (address("__rp1_p0_SysTick") & !1) + 4);
    let other = address("app::CONST");
    let reached = |bytes: &[u8]| {
        let file = object::File::parse(bytes).unwrap();
        cargo_rp1::check_instructions(
            &file,
            OsStr::new("arm-none-eabi-objdump").as_ref(),
            0x2000_b000,
            true,
        )
        .map(|(_, resident, _)| resident.unwrap().safety_path)
    };
    let error = reached(&bytes).unwrap_err().to_string();
    assert!(error.contains("vector 15 of proc0 installs"), "{error}");
    for (at, handler) in vectors {
        put_word(&mut bytes, at, handler);
    }
    assert_eq!(reached(&bytes).unwrap(), Some(2));
    for (at, want) in [
        (pointer, "app::rp1::safety::TABLE +4 points to"),
        (literal, "__rp1_p0_SysTick: addresses"),
    ] {
        let mut changed = bytes.clone();
        put_word(&mut changed, at, other);
        let error = reached(&changed).unwrap_err().to_string();
        assert!(error.contains(want), "{error}");
    }
}
