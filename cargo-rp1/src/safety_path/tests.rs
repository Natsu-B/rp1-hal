use super::*;
use std::collections::BTreeSet;

fn function(start: u32, end: u32, name: &str) -> Function {
    Function {
        start,
        end,
        name: name.to_string(),
    }
}

/// Monitor at 0x1000_0000, backstop at 0x1000_0100 (resident ISRAM 0x1000_0000..0x1000_0400),
/// resident text 0x2000_0000..0x2000_1000. The table is at 0x2000_6000, its rows at 0x2000_6020.
fn image<'a>(functions: &[Function], disassembly: &'a str) -> Image<'a> {
    Image {
        functions: functions.to_vec(),
        statics: vec![
            function(0x2000_5000, 0x2000_5004, "app::CONST"),
            function(0x2000_6000, 0x2000_600c, "app::rp1::safety::TABLE"),
            function(0x2000_6020, 0x2000_6038, "app::rp1::safety::OUTPUTS"),
            function(0x2000_6040, 0x2000_6080, "rp1_hal::safety::io::WORDS"),
            function(0x2000_6080, 0x2000_6084, "app::OTHER"),
            function(0x1000_2000, 0x1000_2008, "rp1_hal::safety::io::MONITOR.0"),
        ],
        sections: vec![
            function(0x1000_0000, 0x1000_0800, ".isram"),
            function(0x2000_0000, 0x2000_1200, ".text.cold"),
            function(0x2000_4000, 0x2000_5000, ".text"),
            function(0x2000_5000, 0x2000_5100, ".rodata"),
            function(0x2000_6000, 0x2000_6100, ".shared"),
            function(0x1000_2000, 0x1000_2100, ".bss"),
            function(0x2000_c000, 0x2000_ff00, ".link"),
        ],
        shared: &GOOD_TABLE,
        disassembly,
        systick_vectors: [0x1000_0001, 0x1000_0101],
        resident_isram: 0x1000_0000..0x1000_0400,
        resident_text: 0x2000_0000..0x2000_1000,
    }
}

/// `.shared` of [`image`]: a constant, the address of the rows and a count.
const GOOD_TABLE: [u8; 12] = [0, 13, 5, 0x56, 0x20, 0x60, 0, 0x20, 3, 0, 0, 0];

fn roots() -> Vec<Function> {
    vec![
        function(0x1000_0000, 0x1000_0010, "__rp1_p0_SysTick"),
        function(0x1000_0100, 0x1000_0110, "__rp1_p1_SysTick"),
    ]
}

const ROOTS: &str = "10000000 <__rp1_p0_SysTick>:
10000000:\tbl\t20000100 <gate>
10000004:\tbeq.n\t10000008 <__rp1_p0_SysTick+0x8>
10000006:\tcbz\tr0, 20000200 <tail>
10000008:\tbx\tlr
10000100 <__rp1_p1_SysTick>:
10000100:\tbx\tlr
";

fn error(image: &Image<'_>) -> String {
    check(true, Some(image)).unwrap_err().to_string()
}

#[test]
fn calls_tail_and_conditional_branches_are_followed_by_address() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!(
        "{ROOTS}20000100 <gate>:\n20000100:\tbx\tlr\n20000200 <tail>:\n20000200:\tbx\tlr\n"
    );
    assert_eq!(check(true, Some(&image(&f, &text))).unwrap(), Some(4));
    // The tail branch's target outside the resident part: named with its path.
    f[3] = function(0x2000_4000, 0x2000_4010, "tail");
    let text = text
        .replace("20000200 <tail>", "20004000 <tail>")
        .replace("20000200:", "20004000:");
    let e = error(&image(&f, &text));
    assert!(e.contains("not resident: __rp1_p0_SysTick -> tail"), "{e}");
    assert!(e.contains("opt-level (\"s\")"), "{e}");
    // Without a name in the listing the address still counts.
    let bare = text.replace("20004000 <tail>\n", "20004000\n");
    assert!(error(&image(&f, &bare)).contains("-> tail"));
}

#[test]
fn a_whole_extent_must_be_resident() {
    let mut f = roots();
    f.push(function(0x2000_0ff0, 0x2000_1010, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = ROOTS.replace("20000100 <gate>", "20000ff0 <gate>");
    let e = error(&image(&f, &text));
    assert!(e.contains("not resident: __rp1_p0_SysTick -> gate"), "{e}");
}

#[test]
fn an_unattributed_or_unreadable_target_fails() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    let e = error(&image(&f, ROOTS));
    assert!(
        e.contains("0x10000006: cbz to 0x20000200, which is in no sized function"),
        "{e}"
    );
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = ROOTS.replace("bl\t20000100 <gate>", "bl\t.L_somewhere");
    let e = error(&image(&f, &text));
    assert!(
        e.contains("0x10000000: branch without a readable target"),
        "{e}"
    );
}

#[test]
fn the_roots_are_the_installed_systick_handlers() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let ok = image(&f, ROOTS);
    assert!(check(true, Some(&ok)).is_ok());
    // A missing handler: no vacuous pass.
    let e = error(&image(&f[1..], ROOTS));
    assert!(e.contains("__rp1_p0_SysTick is missing"), "{e}");
    let e = error(&image(&[], ""));
    assert!(
        e.contains("__rp1_p0_SysTick is missing") && e.contains("__rp1_p1_SysTick is missing"),
        "{e}"
    );
    // The vector installs another function at another address.
    let mut other = image(&f, ROOTS);
    other.systick_vectors[1] = 0x1000_0201;
    let e = error(&other);
    assert!(
        e.contains("vector 15 of proc1 installs 0x10000200, not __rp1_p1_SysTick"),
        "{e}"
    );
    // A handler outside the resident ISRAM (resident text is not enough), or without a body.
    let mut moved = f.clone();
    moved[1] = function(0x2000_0300, 0x2000_0310, "__rp1_p1_SysTick");
    let mut moved_image = image(&moved, ROOTS);
    moved_image.systick_vectors[1] = 0x2000_0301;
    let e = error(&moved_image);
    assert!(
        e.contains("__rp1_p1_SysTick at 0x20000300..0x20000310 is not in the resident ISRAM"),
        "{e}"
    );
    assert!(
        e.contains("__rp1_p1_SysTick at 0x20000300 has no instructions"),
        "{e}"
    );
}

/// The errors of an image whose monitor is `body` (from 0x1000_0000) and whose backstop returns.
fn monitor(body: &str) -> String {
    let functions = [
        function(0x1000_0000, 0x1000_0100, "__rp1_p0_SysTick"),
        function(0x1000_0100, 0x1000_0110, "__rp1_p1_SysTick"),
    ];
    let text = format!("{body}\n10000100:\tbx\tlr\n");
    match check(true, Some(&image(&functions, &text))) {
        Ok(reached) => {
            assert_eq!(reached, Some(2));
            String::new()
        }
        Err(e) => e.to_string(),
    }
}

#[test]
fn an_indirect_branch_fails() {
    for insn in [
        "blx\tr3",
        "bx\tr2",
        "bx\tip",
        "ldr.w\tpc, [r0]",
        "mov\tpc, r1",
        "blxne\tr3",
        "bxhi\tr2",
        "ldrne.w\tpc, [r0]",
        "addne\tpc, r0",
        "ldmiane.w\tr0!, {r1, pc}",
        "ldmdb\tr4, {r4, pc}",
    ] {
        let e = monitor(&format!("10000010:\t{insn}"));
        let insn = insn.replace('\t', " ");
        let want = format!("0x10000010: __rp1_p0_SysTick: indirect branch {insn}");
        assert!(e.contains(&want), "{want}: {e}");
    }
    // Returns, direct branches and stores of pc's neighbours are not indirect branches.
    for insn in [
        "bx\tlr",
        "bxeq\tlr",
        "cbz\tr0, 10000020 <x>",
        "b.n\t10000020 <x>",
        "cmp\tr0, r1",
        "ldr\tr0, [pc, #4]",
    ] {
        assert_eq!(monitor(&format!("10000010:\t{insn}")), "", "{insn}");
    }
    // Also in a function a handler calls.
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let e = error(&image(&f, &format!("{ROOTS}20000104:\tblx\tr0\n")));
    assert!(
        e.contains("0x20000104: gate: indirect branch blx r0"),
        "{e}"
    );
}

#[test]
fn a_return_through_the_stack_needs_its_push() {
    for body in [
        "10000010:\tpush\t{r4, r5, r7, lr}\n10000014:\tpopne\t{r4, r5, r7, pc}\n\
         10000016:\tpop\t{r4, r5, r7, pc}",
        "10000010:\tstmdb\tsp!, {r4, r5, r6, r7, r8, r9, sl, fp, lr}\n\
         10000014:\tldmia.w\tsp!, {r4-r9, sl, fp, pc}",
        "10000010:\tstr.w\tlr, [sp, #-4]!\n10000016:\tldreq.w\tpc, [sp], #4",
    ] {
        assert_eq!(monitor(body), "", "{body}");
    }
    for (body, at) in [
        ("10000010:\tpush\t{r0}\n10000014:\tpopne\t{pc}", 0x1000_0014),
        (
            "10000010:\tpush\t{r4, lr}\n10000012:\tpop\t{r4, r5, pc}",
            0x1000_0012,
        ),
        ("10000010:\tldr.w\tpc, [sp], #4", 0x1000_0010),
    ] {
        let e = monitor(body);
        let want = format!("0x{at:08x}: __rp1_p0_SysTick: ");
        assert!(
            e.contains(&want) && e.contains("pops pc without a push of lr"),
            "{e}"
        );
    }
}

#[test]
fn a_branch_table_stays_in_its_function() {
    // tbh with two entries, tbb with three entries and its alignment byte.
    let tbh = "10000010:\ttbh\t[pc, r3, lsl #1]\n10000014:\t.word\t0x00040002\n\
               10000018:\tnop\n1000001c:\tbx\tlr";
    let tbb = "10000010:\ttbb\t[pc, r3]\n10000014:\t.short\t0x0402\n\
               10000016:\t.short\t0x0002\n10000018:\tnop\n1000001c:\tbx\tlr";
    assert_eq!(monitor(tbh), "");
    assert_eq!(monitor(tbb), "");
    for (body, want) in [
        // Out of the function, and between two instructions of it.
        (
            tbh.replace("0x0004", "0x0100"),
            "of tbh to 0x10000214, which is no instruction of the function",
        ),
        (
            tbh.replace("0x0004", "0x0003"),
            "of tbh to 0x1000001a, which is no instruction of the function",
        ),
        (
            tbb.replace("0x0402", "0xff02"),
            "of tbb to 0x10000212, which is no instruction of the function",
        ),
        // Only the last byte of a tbb table may be padding.
        (
            tbb.replace("0x0402", "0x0002"),
            "of tbb to 0x10000014, which is no instruction of the function",
        ),
        // No table after the instruction, or one somewhere else.
        (
            "10000010:\ttbb\t[pc, r3]\n10000014:\tnop".to_string(),
            "of tbb [pc, r3] cannot be read",
        ),
        (
            tbb.replace("[pc, r3]", "[r2, r3]"),
            "of tbb [r2, r3] cannot be read",
        ),
    ] {
        let e = monitor(&body);
        assert!(
            e.contains(&format!(
                "0x10000010: __rp1_p0_SysTick: branch table {want}"
            )),
            "{want}: {e}"
        );
    }
}

#[test]
fn data_addresses_are_resident() {
    let pair = |address: u32| {
        format!(
            "10000010:\tmovw\tr4, #{}\n10000014:\tldr\tr0, [r1]\n10000018:\tmovt\tr4, #{}",
            address & 0xffff,
            address >> 16
        )
    };
    let word = |address: u32| format!("10000040:\t.word\t0x{address:08x}");
    // The gate's words, the table, its rows, a split monitor state, resident code, the link
    // page, registers and constants outside every section.
    for address in [
        0x2000_6044,
        0x2000_6000,
        0x2000_6020,
        0x1000_2004,
        0x2000_0100,
        0x2000_c050,
        0x400d_0064,
        0xe000_e018,
        0x0fff_fffe,
    ] {
        assert_eq!(monitor(&pair(address)), "", "{address:#x}");
        assert_eq!(monitor(&word(address)), "", "{address:#x}");
    }
    for (address, what) in [
        (0x2000_5000, "0x20005000 (app::CONST) in .rodata"),
        (0x2000_6080, "0x20006080 (app::OTHER) in .shared"),
        (0x2000_6090, "0x20006090 (no sized symbol) in .shared"),
        (0x1000_2010, "0x10002010 (no sized symbol) in .bss"),
        (0x2000_4000, "0x20004000 (no sized symbol) in .text"),
    ] {
        for (body, at) in [(pair(address), "0x10000018"), (word(address), "0x10000040")] {
            let e = monitor(&body);
            let want = format!("{at}: __rp1_p0_SysTick: addresses {what}, not a resident static");
            assert!(e.contains(&want), "{want}: {e}");
        }
    }
    // Both low halves of an `ite` pair count, and an address without its low half is refused.
    let e = monitor(
        "10000010:\tmovwne\tr4, #20480\n10000014:\tmovweq\tr4, #24640\n\
         10000018:\tmovt\tr4, #8192",
    );
    assert!(e.contains("(app::CONST)"), "{e}");
    let e = monitor("10000018:\tmovt\tr4, #8192");
    assert!(
        e.contains("__rp1_p0_SysTick: movt of an image address without its movw"),
        "{e}"
    );
}

#[test]
fn only_the_named_statics_are_resident() {
    for name in [
        "rp1_hal::safety::io::BACKSTOP",
        "rp1_hal::safety::io::BACKSTOP.3",
        "app::rp1::safety::TABLE",
        "safe_outputs::probe::DUE.0",
    ] {
        assert!(resident_static(name), "{name}");
    }
    for name in [
        "app::io::WORDS",
        "app::rp1::safety::TABLE2",
        "rp1_hal::safety::io::OTHER",
        "app::probe::STATS",
    ] {
        assert!(!resident_static(name), "{name}");
    }
    // As the symbol table spells a static that the optimizer split.
    assert!(resident_static(&crate::hot_exits::demangle(
        "_RNvNtNtCsIc9UKNfyQk_7rp1_hal6safety2io8BACKSTOP.0"
    )));
}

#[test]
fn the_table_is_in_shared_sram_and_points_into_its_rows() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    assert!(check(true, Some(&image(&f, ROOTS))).is_ok());
    let mut stray = GOOD_TABLE;
    stray[4..8].copy_from_slice(&0x2000_500d_u32.to_le_bytes());
    let mut i = image(&f, ROOTS);
    i.shared = &stray;
    let e = error(&i);
    assert!(
        e.contains(
            "app::rp1::safety::TABLE +4 points to 0x2000500d in .rodata, not into \
             app::rp1::safety::OUTPUTS"
        ),
        "{e}"
    );
    let mut i = image(&f, ROOTS);
    i.shared = &GOOD_TABLE[..8];
    let e = error(&i);
    assert!(e.contains("TABLE +8 has no contents"), "{e}");
    let mut i = image(&f, ROOTS);
    i.statics[2].name = "app::anon".to_string();
    let e = error(&i);
    assert!(
        e.contains("expected one static rp1::safety::OUTPUTS, found 0"),
        "{e}"
    );
    let mut i = image(&f, ROOTS);
    i.statics[1] = function(0x2000_5010, 0x2000_501c, "app::rp1::safety::TABLE");
    let e = error(&i);
    assert!(
        e.contains("app::rp1::safety::TABLE at 0x20005010 is in .rodata, not in .shared"),
        "{e}"
    );
}

#[test]
fn a_thunk_is_checked_and_followed() {
    let mut f = roots();
    f.push(function(
        0x1000_0200,
        0x1000_020c,
        "__Thumbv7ABSLongThunk_gate",
    ));
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let thunk = "10000200 <__Thumbv7ABSLongThunk_gate>:
10000200:\tmovw\tip, #257\t@ 0x101
10000204:\tmovt\tip, #8192\t@ 0x2000
10000208:\tbx\tip
";
    let text = format!(
        "{}{thunk}",
        ROOTS.replace(
            "bl\t20000100 <gate>",
            "bl\t10000200 <__Thumbv7ABSLongThunk_gate>"
        )
    );
    assert_eq!(check(true, Some(&image(&f, &text))).unwrap(), Some(5));
    // A thunk to code outside the resident part.
    let far = text.replace("#8192\t@ 0x2000", "#8193\t@ 0x2001");
    f.push(function(0x2001_0100, 0x2001_0110, "far"));
    let e = error(&image(&f, &far));
    assert!(
        e.contains("__rp1_p0_SysTick -> __Thumbv7ABSLongThunk_gate -> far"),
        "{e}"
    );
    // Anything else under a thunk's name.
    let odd = text.replace("bx\tip", "bx\tr0");
    let e = error(&image(&f, &odd));
    assert!(e.contains("is not a movw/movt/bx ip thunk"), "{e}");
}

/// A thunk is entered at its start only, and a sized symbol over the same bytes is refused: it
/// would hide the thunk's jump from the walk.
#[test]
fn a_thunk_hidden_or_entered_inside_is_refused() {
    let mut f = roots();
    f.push(function(
        0x1000_0200,
        0x1000_020c,
        "__Thumbv7ABSLongThunk_gate",
    ));
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let thunk = "10000200 <__Thumbv7ABSLongThunk_gate>:
10000200:\tmovw\tip, #257\t@ 0x101
10000204:\tmovt\tip, #8192\t@ 0x2000
10000208:\tbx\tip
";
    let text = format!(
        "{}{thunk}",
        ROOTS.replace(
            "bl\t20000100 <gate>",
            "bl\t10000200 <__Thumbv7ABSLongThunk_gate>"
        )
    );
    // A competing symbol that sorts first at the same address.
    let mut hidden = f.clone();
    hidden.push(function(0x1000_0200, 0x1000_020c, "_RNvCs_alias"));
    let e = error(&image(&hidden, &text));
    assert!(
        e.contains("0x10000000: bl to 0x10000200, where thunk __Thumbv7ABSLongThunk_gate overlaps _RNvCs_alias"),
        "{e}"
    );
    // A branch into the middle of the thunk.
    let inside = text.replace("bl\t10000200 <", "bl\t10000204 <");
    let e = error(&image(&f, &inside));
    assert!(
        e.contains("0x10000204, inside thunk __Thumbv7ABSLongThunk_gate"),
        "{e}"
    );
}

#[test]
fn the_terminal_hook_is_a_root_when_it_is_a_function() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    f.push(function(0x2000_0300, 0x2000_0310, TERMINAL_HOOK));
    f.push(function(0x2000_4000, 0x2000_4010, "status_word"));
    let text =
        format!("{ROOTS}20000300 <{TERMINAL_HOOK}>:\n20000300:\tbl\t20004000 <status_word>\n");
    let e = error(&image(&f, &text));
    assert!(
        e.contains(&format!("not resident: {TERMINAL_HOOK} -> status_word")),
        "{e}"
    );
}

#[test]
fn the_note_decides_whether_the_rule_applies() {
    let mut f = roots();
    f.push(function(0x2000_4000, 0x2000_4010, "gate"));
    let text = ROOTS.replace("20000100 <gate>", "20004000 <gate>");
    // Without safety outputs a SysTick handler may call anything.
    assert_eq!(check(false, Some(&image(&f, &text))).unwrap(), None);
    assert_eq!(check(false, None).unwrap(), None);
    // Safety outputs without a resident part, or a hook without them: refused.
    assert!(
        check(true, None)
            .unwrap_err()
            .to_string()
            .contains("no resident part")
    );
    f.push(function(0x2000_0300, 0x2000_0310, TERMINAL_HOOK));
    let e = check(false, Some(&image(&f, &text)))
        .unwrap_err()
        .to_string();
    assert!(e.contains("different builds"), "{e}");
}

/// Sections, the two SysTick vectors, `nm -S` lines (data symbols demangled), the words of the
/// table, `objdump -d` lines and the expected walk of a real image: how many functions it
/// reaches, those not resident, and the instructions that address data that is not resident. `lab/safe-outputs/test_static_check_agreement.py` runs the lab check on the
/// same files and expects the same.
pub(crate) struct Fixture {
    pub image: String,
    pub vectors: [u32; 2],
    pub functions: Vec<Function>,
    pub statics: Vec<Function>,
    pub sections: Vec<Function>,
    pub shared: Vec<u8>,
    pub isram: Range<u32>,
    pub text: Range<u32>,
    pub disassembly: String,
    pub reached: usize,
    pub outside: BTreeSet<String>,
    pub data: BTreeSet<u32>,
}

fn fixture(name: &str) -> Fixture {
    let path = format!(
        "{}/tests/fixtures/safety-path/{name}.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).unwrap();
    let mut part = "";
    let mut f = Fixture {
        image: name.to_string(),
        vectors: [0; 2],
        functions: Vec::new(),
        statics: Vec::new(),
        sections: Vec::new(),
        shared: Vec::new(),
        isram: 0..0,
        text: 0..0,
        disassembly: String::new(),
        reached: 0,
        outside: BTreeSet::new(),
        data: BTreeSet::new(),
    };
    let mut table = Vec::new();
    let mut marks = BTreeMap::new();
    let hex = |s: &str| u32::from_str_radix(s, 16).unwrap();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("# ") {
            part = p;
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        match part {
            "sections" => f
                .sections
                .push(function(hex(words[1]), hex(words[2]), words[0])),
            "table" => table.extend(hex(words[0]).to_le_bytes()),
            "vectors" => f.vectors = [hex(words[0]), hex(words[1])],
            "symbols" if words.len() == 4 => {
                let start = hex(words[0]) & !1;
                let symbols = match words[2] {
                    "t" | "T" => &mut f.functions,
                    _ => &mut f.statics,
                };
                symbols.push(function(start, start + hex(words[1]), words[3]));
            }
            "symbols" => {
                marks.insert(words[2].to_string(), hex(words[0]));
            }
            "disassembly" => {
                f.disassembly.push_str(line);
                f.disassembly.push('\n');
            }
            "expect" if words[0] == "reached" => f.reached = words[1].parse().unwrap(),
            "expect" if words[0] == "data" => {
                f.data.insert(hex(words[1]));
            }
            "expect" => {
                f.outside.insert(words[1].to_string());
            }
            _ => {}
        }
    }
    let at = f.statics.iter().find(|s| s.name.ends_with(TABLE)).unwrap();
    let shared = f.sections.iter().find(|s| s.name == ".shared").unwrap();
    f.shared = vec![0; (shared.end - shared.start) as usize];
    f.shared[(at.start - shared.start) as usize..][..table.len()].copy_from_slice(&table);
    f.isram = marks["__rp1_resident_isram"]..marks["__rp1_resident_isram_end"];
    f.text = marks["__rp1_resident_text"]..marks["__rp1_resident_text_end"];
    f
}

/// The release images pass; the "z" image fails with the two functions the lab check names and
/// the data its terminal hook reads from `.rodata`.
#[test]
fn real_images_agree_with_the_lab_check() {
    for name in [
        "release-servo-skeleton",
        "release-safe-outputs",
        "z-safe-outputs",
    ] {
        let f = fixture(name);
        let image = Image {
            functions: f.functions.clone(),
            statics: f.statics.clone(),
            sections: f.sections.clone(),
            shared: &f.shared,
            disassembly: &f.disassembly,
            systick_vectors: f.vectors,
            resident_isram: f.isram.clone(),
            resident_text: f.text.clone(),
        };
        let walk = walk(&image);
        // The other rules hold in all three.
        let data: BTreeSet<u32> = walk
            .errors
            .iter()
            .map(|e| {
                assert!(e.contains("not a resident static"), "{}: {e}", f.image);
                u32::from_str_radix(&e[2..10], 16).unwrap()
            })
            .collect();
        assert_eq!(data, f.data, "{}: {:?}", f.image, walk.errors);
        assert_eq!(walk.reached.len(), f.reached, "{}", f.image);
        let outside: BTreeSet<String> = walk.outside.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(outside, f.outside, "{}", f.image);
        assert_eq!(
            check(true, Some(&image)).is_ok(),
            f.outside.is_empty() && f.data.is_empty(),
            "{}",
            f.image
        );
    }
}
