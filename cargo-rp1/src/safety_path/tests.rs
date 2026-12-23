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
10000000:\tpush\t{r4, lr}
10000002:\tbl\t20000100 <gate>
10000006:\tpop.w\t{r4, lr}
1000000a:\tb.w\t20000200 <tail>
10000100 <__rp1_p1_SysTick>:
10000100:\tbx\tlr
";
/// `gate` and `tail` of [`ROOTS`].
const CALLEES: &str = "20000100:\tbx\tlr\n20000200:\tbx\tlr\n";

fn error(image: &Image<'_>) -> String {
    check(true, Some(image)).unwrap_err().to_string()
}

#[test]
fn calls_tail_and_conditional_branches_are_followed_by_address() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!("{ROOTS}{CALLEES}");
    assert_eq!(check(true, Some(&image(&f, &text))).unwrap(), Some(4));
    // A conditional branch and a cbz that alone reach a function outside the resident part.
    for branch in ["bne.w\t20004000 <far>", "cbz\tr0, 20004000 <far>"] {
        f.push(function(0x2000_4000, 0x2000_4010, "far"));
        let text = format!(
            "{}20004000:\tbx\tlr\n",
            text.replace(
                "10000100:\tbx\tlr\n",
                &format!("10000100:\t{branch}\n10000104:\tbx\tlr\n")
            )
        );
        let e = error(&image(&f, &text));
        assert!(e.contains("not resident: __rp1_p1_SysTick -> far"), "{e}");
        f.pop();
    }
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
        e.contains("0x1000000a: b.w to 0x20000200, which is in no sized function"),
        "{e}"
    );
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = ROOTS.replace("bl\t20000100 <gate>", "bl\t.L_somewhere");
    let e = error(&image(&f, &text));
    assert!(
        e.contains("0x10000002: branch without a readable target"),
        "{e}"
    );
}

#[test]
fn the_roots_are_the_installed_systick_handlers() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!("{ROOTS}{CALLEES}");
    let ok = image(&f, &text);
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
    let mut other = image(&f, &text);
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

/// The errors of an image whose monitor (0x1000_0000..0x1000_0100) is `body`, offsets and
/// instructions, and whose backstop returns.
fn monitor(body: &[(u32, &str)]) -> String {
    let functions = [
        function(0x1000_0000, 0x1000_0100, "__rp1_p0_SysTick"),
        function(0x1000_0100, 0x1000_0110, "__rp1_p1_SysTick"),
    ];
    let mut text = String::from("10000100:\tbx\tlr\n");
    for (offset, line) in body {
        text += &format!("{:08x}:\t{line}\n", 0x1000_0000 + offset);
    }
    match check(true, Some(&image(&functions, &text))) {
        Ok(reached) => {
            assert_eq!(reached, Some(2));
            String::new()
        }
        Err(e) => e.to_string(),
    }
}

fn accepted(body: &[(u32, &str)]) {
    assert_eq!(monitor(body), "", "{body:?}");
}

/// The monitor `body` fails at offset `at` with `want`.
fn refused(body: &[(u32, &str)], at: u32, want: &str) {
    let e = monitor(body);
    let want = format!("0x{:08x}: __rp1_p0_SysTick: {want}", 0x1000_0000 + at);
    assert!(e.contains(&want), "{want}\n{body:?}\n{e}");
}

#[test]
fn an_indirect_branch_fails() {
    for insn in [
        "blx\tr3",
        "bx\tr2",
        "bx\tip",
        "ldr.w\tpc, [r0]",
        "mov\tpc, r1",
        "mov\tpc, lr",
        "blxne\tr3",
        "bxhi\tr2",
        "ldrne.w\tpc, [r0]",
        "addne\tpc, r0",
        "ldmiane.w\tr0!, {r1, pc}",
        "ldmdb\tr4, {r4, pc}",
    ] {
        let want = format!("indirect branch {}", insn.replace('\t', " "));
        refused(&[(0, insn), (4, "bx\tlr")], 0, &want);
    }
    for insn in ["bxeq\tlr", "cbz\tr0, 10000004 <x>", "cmp\tr0, r1"] {
        accepted(&[(0, insn), (4, "bx\tlr")]);
    }
    // Also in a function a handler calls.
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!("{ROOTS}{CALLEES}20000104:\tblx\tr0\n");
    let e = error(&image(&f, &text));
    assert!(
        e.contains("0x20000104: gate: indirect branch blx r0"),
        "{e}"
    );
}

#[test]
fn a_function_returns_with_the_lr_it_was_entered_with() {
    // The compiler's shapes: a split frame, a conditional return, single words, a tail call's
    // epilogue, and a scratch word discarded into another register.
    accepted(&[
        (0x00, "push\t{r4, r5, r7, lr}"),
        (0x02, "add\tr7, sp, #8"),
        (0x04, "stmdb\tsp!, {r8, r9, sl, fp}"),
        (0x08, "sub\tsp, #28"),
        (0x0a, "strd\tr0, r1, [sp, #20]"),
        (0x0e, "bl\t10000100 <x>"),
        (0x12, "add\tsp, #28"),
        (0x14, "ldmia.w\tsp!, {r8-r9, sl, fp}"),
        (0x18, "pop\t{r4, r5, r7, pc}"),
    ]);
    accepted(&[
        (0x00, "push\t{r4, lr}"),
        (0x02, "cmp\tr0, #0"),
        (0x04, "it\teq"),
        (0x06, "popeq\t{r4, pc}"),
        (0x08, "pop\t{r4, pc}"),
    ]);
    accepted(&[
        (0x00, "str.w\tlr, [sp, #-4]!"),
        (0x04, "bl\t10000100 <x>"),
        (0x08, "ldr.w\tpc, [sp], #4"),
    ]);
    accepted(&[
        (0x00, "push\t{r4, lr}"),
        (0x02, "bl\t10000100 <x>"),
        (0x06, "pop.w\t{r4, lr}"),
        (0x0a, "bx\tlr"),
    ]);
    accepted(&[(0x00, "push\t{r3, lr}"), (0x02, "pop\t{r2, pc}")]);

    let leaves = |insn: &str| format!("{insn} leaves without restoring the saved lr and sp");
    // Another path's push of lr, or an earlier one, does not cover the word the pop reads.
    refused(
        &[
            (0x00, "cbz\tr0, 10000006 <x>"),
            (0x02, "push\t{lr}"),
            (0x04, "pop\t{pc}"),
            (0x06, "push\t{r1}"),
            (0x08, "pop\t{pc}"),
        ],
        0x06,
        "push {r1} lowers sp outside a prologue",
    );
    refused(
        &[
            (0x00, "push\t{lr}"),
            (0x02, "push\t{r1}"),
            (0x04, "pop\t{pc}"),
        ],
        0x04,
        &leaves("pop {pc}"),
    );
    refused(
        &[(0x00, "push\t{r0}"), (0x02, "pop\t{pc}")],
        0x02,
        &leaves("pop {pc}"),
    );
    refused(
        &[(0x00, "push\t{r4, lr}"), (0x02, "pop\t{r4, r5, pc}")],
        0x02,
        &leaves("pop {r4, r5, pc}"),
    );
    refused(
        &[(0x00, "ldr.w\tpc, [sp], #4")],
        0x00,
        &leaves("ldr.w pc, [sp], #4"),
    );
    // A branch into the epilogue, a conditional part of it, and work between it and the exit.
    refused(
        &[
            (0x00, "push\t{r4, lr}"),
            (0x02, "sub\tsp, #8"),
            (0x04, "cbz\tr0, 10000008 <x>"),
            (0x06, "add\tsp, #8"),
            (0x08, "pop\t{r4, pc}"),
        ],
        0x08,
        &leaves("pop {r4, pc}"),
    );
    refused(
        &[
            (0x00, "push\t{r4, lr}"),
            (0x02, "sub\tsp, #8"),
            (0x04, "addne\tsp, #8"),
            (0x06, "pop\t{r4, pc}"),
        ],
        0x06,
        &leaves("pop {r4, pc}"),
    );
    refused(
        &[
            (0x00, "push\t{r4, lr}"),
            (0x02, "pop\t{r4, lr}"),
            (0x04, "bl\t10000100 <x>"),
            (0x08, "bx\tlr"),
        ],
        0x08,
        &leaves("bx lr"),
    );
    // lr replaced, before a return, a tail call and a push.
    refused(
        &[(0x00, "mov\tlr, r3"), (0x02, "bx\tlr")],
        0x02,
        &leaves("bx lr"),
    );
    refused(
        &[(0x00, "bl\t10000100 <x>"), (0x04, "b.w\t10000100 <x>")],
        0x04,
        &leaves("b.w 10000100"),
    );
    refused(
        &[
            (0x00, "mov\tlr, r3"),
            (0x02, "push\t{lr}"),
            (0x04, "pop\t{pc}"),
        ],
        0x02,
        "push {lr} lowers sp outside a prologue",
    );
    // The saved word or the caller's stack overwritten.
    let overwrites = |insn: &str| {
        format!(
            "{} may overwrite the saved lr or the caller's stack",
            insn.replace('\t', " ")
        )
    };
    for store in [
        "str\tr0, [sp, #12]",
        "strd\tr0, r1, [sp, #8]",
        "str.w\tr0, [sp, r1]",
        "str\tr0, [sp, #16]",
        "stmia.w\tsp, {r0, r1}",
    ] {
        refused(
            &[
                (0x00, "push\t{r4, lr}"),
                (0x02, "sub\tsp, #8"),
                (0x04, store),
                (0x08, "add\tsp, #8"),
                (0x0a, "pop\t{r4, pc}"),
            ],
            0x04,
            &overwrites(store),
        );
    }
    // Without a frame, in one without lr, and between two parts of the prologue.
    let store = "str\tr0, [sp, #24]";
    refused(&[(0x00, store), (0x02, "bx\tlr")], 0x00, &overwrites(store));
    for (store, ok) in [("str\tr0, [sp, #4]", true), ("str\tr0, [sp, #8]", false)] {
        let body = [
            (0x00, "sub\tsp, #8"),
            (0x02, store),
            (0x04, "add\tsp, #8"),
            (0x06, "bx\tlr"),
        ];
        if ok {
            accepted(&body);
        } else {
            refused(&body, 0x02, &overwrites(store));
        }
    }
    refused(
        &[
            (0x00, "push\t{r4, lr}"),
            (0x02, "stmia.w\tsp, {r0, r1}"),
            (0x06, "sub\tsp, #8"),
            (0x08, "add\tsp, #8"),
            (0x0a, "pop\t{r4, pc}"),
        ],
        0x06,
        "sub sp, #8 lowers sp outside a prologue",
    );
    // A conditional instruction between two parts of the prologue.
    refused(
        &[
            (0x00, "push\t{lr}"),
            (0x02, "it\tne"),
            (0x04, "movne\tr1, #0"),
            (0x06, "sub\tsp, #8"),
            (0x08, "add\tsp, #8"),
            (0x0a, "pop\t{pc}"),
        ],
        0x06,
        "sub sp, #8 lowers sp outside a prologue",
    );
    // sp raised between two parts of the prologue: the saved lr lies below it for a while.
    for body in [
        ["push\t{lr}", "add\tsp, #8", "sub\tsp, #8", "pop\t{pc}"],
        ["push\t{lr}", "pop\t{r1}", "push\t{r2}", "pop\t{pc}"],
        [
            "push\t{lr}",
            "ldr.w\tr1, [sp], #4",
            "push\t{r2}",
            "pop\t{pc}",
        ],
    ] {
        let lines: Vec<_> = (0..).step_by(4).zip(body).collect();
        let want = format!(
            "{} lowers sp outside a prologue",
            body[2].replace('\t', " ")
        );
        refused(&lines, 8, &want);
    }
    // sp raised on a way that does not leave.
    refused(
        &[
            (0x00, "push\t{r4, lr}"),
            (0x02, "add\tsp, #8"),
            (0x04, "b.n\t10000004 <x>"),
        ],
        0x02,
        "add sp, #8 raises sp away from an exit",
    );
    // sp changed in a way the check does not read.
    for change in [
        "mov\tsp, r7",
        "sub.w\tsp, r7, #8",
        "msr\tMSP, r0",
        "msr\tCONTROL, r0",
        "ldr\tr0, [sp, #8]!",
    ] {
        refused(
            &[(0x00, change), (0x04, "bx\tlr")],
            0x00,
            &format!("{} changes sp in an unknown way", change.replace('\t', " ")),
        );
    }
}

#[test]
fn an_exception_instruction_is_refused() {
    for insn in ["svc\t0", "bkpt\t0x0000", "udf\t#254"] {
        let want = format!("{} raises an exception", insn.replace('\t', " "));
        refused(&[(0, insn), (2, "bx\tlr")], 0, &want);
    }
}

#[test]
fn control_runs_into_instructions_only() {
    // `.short 0x4718` is `bx r3`, as data.
    refused(
        &[
            (0x00, "b.n\t10000004 <x>"),
            (0x02, "nop"),
            (0x04, ".short\t0x4718"),
        ],
        0x00,
        "b.n to 0x10000004, which is no instruction of the function",
    );
    refused(
        &[(0x00, "nop"), (0x02, ".short\t0x4718")],
        0x00,
        "nop runs into 0x10000002, which is no instruction of the function",
    );
    refused(
        &[(0x00, "bx\tlr"), (0x02, "undefined")],
        0x02,
        "undefined cannot be read",
    );
    refused(&[(0x02, "bx\tlr")], 0x00, "has no instruction at its start");
    // Off the end.
    refused(
        &[(0x00, "movs\tr0, #0")],
        0x00,
        "movs r0, #0 runs into 0x10000100",
    );
    // Alignment before data that no path reaches.
    accepted(&[(0x00, "bx\tlr"), (0x02, "nop"), (0x04, ".word\t0x00000001")]);
}

#[test]
fn a_listing_in_another_format_is_refused() {
    for line in [
        "4798      \tblx\tr3",
        "blx\tr3 ; comment",
        "ldmia.w\tr4!, {r0, unknown, r3}",
        "movt\tr1, #8192 ; 0x2000",
        "mov.w\tr0, #0x20005000",
        "mcr\t15, 0, r0, cr7, cr5, 0",
    ] {
        let e = monitor(&[(0, line), (4, "bx\tlr")]);
        assert!(
            e.contains("0x10000000: __rp1_p0_SysTick: ") && e.contains("cannot be read"),
            "{e}"
        );
    }
    let e = monitor(&[(0, "blx\tr3"), (0, "nop"), (4, "bx\tlr")]);
    assert!(
        e.contains("0x10000000: two instructions in the listing"),
        "{e}"
    );
}

/// Functions that share bytes hide each other's instructions.
#[test]
fn symbols_of_different_extents_over_one_function_are_refused() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!("{ROOTS}{CALLEES}20000102:\tbx\tr3\n");
    // The same extent under two names is one function.
    f.push(function(0x2000_0200, 0x2000_0210, "tail_alias"));
    assert!(check(true, Some(&image(&f, &format!("{ROOTS}{CALLEES}")))).is_ok());
    f.push(function(0x2000_0100, 0x2000_0102, "short_alias"));
    let e = error(&image(&f, &text));
    assert!(
        e.contains("0x20000100: short_alias shares bytes with gate (0x20000100..0x20000110)"),
        "{e}"
    );
    // A branch past the start of a function.
    let inside = ROOTS.replace("bl\t20000100", "bl\t20000102");
    let e = error(&image(
        &f[..4],
        &format!("{inside}{CALLEES}20000102:\tbx\tlr\n"),
    ));
    assert!(
        e.contains("0x10000002: bl to 0x20000102, inside gate (at 0x20000100)"),
        "{e}"
    );
}

#[test]
fn a_branch_table_stays_in_its_function() {
    let table = |branch: &'static str, data: &'static str| {
        [
            (0x00, branch),
            (0x04, data),
            (0x08, "nop"),
            (0x0a, "nop"),
            (0x0c, "bx\tlr"),
        ]
    };
    let (tbh, tbb) = ("tbh\t[pc, r3, lsl #1]", "tbb\t[pc, r3]");
    accepted(&table(tbh, ".word\t0x00040002"));
    accepted(&table(tbb, ".word\t0x03020402"));
    // Two halfwords that look like an address of the image are no address.
    let outside = "which is no instruction of the function";
    for (branch, data, want) in [
        (
            tbh,
            ".word\t0x01000002",
            format!("of tbh to 0x10000204, {outside}"),
        ),
        (
            tbh,
            ".word\t0x20000002",
            format!("of tbh to 0x10004004, {outside}"),
        ),
        (
            tbh,
            ".word\t0x00050002",
            format!("of tbh to 0x1000000e, {outside}"),
        ),
        (
            tbb,
            ".word\t0x0202ff02",
            format!("of tbb to 0x10000202, {outside}"),
        ),
        // The last byte may be an entry or alignment: nothing tells.
        (
            tbb,
            ".word\t0x00020202",
            format!("of tbb to 0x10000004, {outside}"),
        ),
        (tbb, "nop", "of tbb [pc, r3] cannot be read".into()),
        (
            "tbb\t[r2, r3]",
            ".word\t0x02020202",
            "of tbb [r2, r3] cannot be read".into(),
        ),
    ] {
        let body = table(branch, data);
        refused(&body, 0, &format!("branch table {want}"));
        assert!(!monitor(&body).contains("addresses"), "{body:?}");
    }
}

#[test]
fn data_addresses_are_resident() {
    // The gate's words, the table, its rows, a split monitor state, resident code, the link
    // page, registers and constants outside every section.
    let built = |address: u32| {
        [
            format!("movw\tr4, #{}", address & 0xffff),
            format!("movt\tr4, #{}", address >> 16),
            format!(".word\t0x{address:08x}"),
        ]
    };
    let pair = |[low, high, _]: &[String; 3]| {
        monitor(&[
            (0, low),
            (4, "ldr\tr0, [r1, #0]"),
            (6, high),
            (0xa, "bx\tlr"),
        ])
    };
    let literal = |[.., word]: &[String; 3]| {
        monitor(&[
            (0, "ldr\tr0, [pc, #4]"),
            (2, "bx\tlr"),
            (4, "nop"),
            (8, word),
        ])
    };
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
        0x1000_4000,
        0x2001_0000,
    ] {
        let built = built(address);
        assert_eq!(pair(&built), "", "{address:#x}");
        assert_eq!(literal(&built), "", "{address:#x}");
    }
    for (address, what) in [
        (0x2000_5000, "0x20005000 (app::CONST) in .rodata"),
        (0x2000_6080, "0x20006080 (app::OTHER) in .shared"),
        (0x2000_6090, "0x20006090 (no sized symbol) in .shared"),
        (0x1000_2010, "0x10002010 (no sized symbol) in .bss"),
        (0x2000_4000, "0x20004000 (no sized symbol) in .text"),
        // The stack of a core, and shared SRAM of the image, in no section.
        (0x1000_3000, "0x10003000 (no sized symbol) in no section"),
        (0x2000_a000, "0x2000a000 (no sized symbol) in no section"),
    ] {
        let built = built(address);
        for (e, at) in [
            (pair(&built), "0x10000006"),
            (literal(&built), "0x10000008"),
        ] {
            let want = format!("{at}: __rp1_p0_SysTick: addresses {what}, not a resident static");
            assert!(e.contains(&want), "{want}: {e}");
        }
    }
    refused(
        &[(0, "mov.w\tr0, #536891392"), (4, "bx\tlr")],
        0,
        "addresses 0x20005000 (app::CONST) in .rodata",
    );
}

/// The cases of `lab/test_safe_outputs.py`, for the layout of [`image`].
#[test]
fn an_access_at_an_offset_stays_in_the_resident_statics() {
    // WORDS is 0x2000_6040..0x2000_6080, OUTPUTS ends at 0x2000_6038, app::OTHER follows WORDS.
    let words = ["movw\tr0, #24640", "movt\tr0, #8192"];
    let rows = ["movw\tr0, #24608", "movt\tr0, #8192"];
    let second = ["movw\tr0, #24648", "movt\tr0, #8192"];
    let link = ["movw\tr0, #49152", "movt\tr0, #8192"];
    let kept = ["movw\tr4, #24640", "movt\tr4, #8192"];
    // 0x0fff_f800, below the image.
    let below = ["movw\tr0, #63488", "movt\tr0, #4095"];
    let code = ["mov.w\tr0, #268435456", "nop"];
    let literal = ["ldr\tr0, [pc, #60]", "nop"];
    let call = "bl\t10000100 <x>";
    let cases: &[([&str; 2], &[&str], Option<u32>)] = &[
        (words, &["ldr\tr1, [r0, #60]"], None),
        (words, &["ldr\tr1, [r0, #64]"], Some(0x2000_6080)),
        (words, &["ldr\tr1, [r0, #61]"], Some(0x2000_6080)),
        (words, &["strb.w\tr1, [r0, #63]"], None),
        (words, &["strh.w\tr1, [r0, #63]"], Some(0x2000_6080)),
        (words, &["ldrd\tr2, r3, [r0, #56]"], None),
        (words, &["strd\tr2, r3, [r0, #60]"], Some(0x2000_6080)),
        (words, &["ldr.w\tr1, [r0, #-4]"], Some(0x2000_603c)),
        (words, &["ldr.w\tr1, [r0, #-32]"], None),
        (words, &["ldr.w\tr1, [r0, #64]!"], Some(0x2000_6080)),
        (words, &["ldr.w\tr1, [r0], #64"], None),
        (second, &["ldmdb\tr0, {r1, r2}"], None),
        (rows, &["ldmdb\tr0, {r1, r2}"], Some(0x2000_6018)),
        (words, &["stmia\tr0!, {r1, r2}", "ldr\tr1, [r0, #64]"], None),
        (link, &["ldr.w\tr1, [r0, #4092]"], None),
        (link, &["ldr.w\tr1, [r0, #-4]"], Some(0x2000_bffc)),
        // Code past the resident part, at a wide offset.
        (code, &["str.w\tr1, [r0, #1020]"], None),
        (code, &["str.w\tr1, [r0, #1024]"], Some(0x1000_0400)),
        // Past the end of the section.
        (code, &["str.w\tr1, [r0, #2048]"], Some(0x1000_0800)),
        // From an address outside the image into it.
        (below, &["ldr.w\tr1, [r0, #3068]"], None),
        (below, &["ldr.w\tr1, [r0, #3072]"], Some(0x1000_0400)),
        // The address stays through reads, a conditional write, and in a register a call keeps.
        (
            words,
            &["cmp\tr0, #0", "movne\tr0, #0", "ldr\tr1, [r0, #64]"],
            Some(0x2000_6080),
        ),
        (words, &["ldr\tr0, [r0, #0]", "ldr\tr1, [r0, #64]"], None),
        (words, &[call, "ldr\tr1, [r0, #64]"], None),
        (kept, &[call, "ldr\tr1, [r4, #64]"], Some(0x2000_6080)),
        // Along a taken branch, over a write on the other way.
        (
            words,
            &[
                "cbz\tr1, 10000014 <x>",
                "movs\tr0, #0",
                "nop",
                "ldr\tr1, [r0, #64]",
            ],
            Some(0x2000_6080),
        ),
        // From a literal, and not through an index register.
        (literal, &["ldr\tr1, [r0, #64]"], Some(0x2000_6080)),
        (literal, &["ldr\tr1, [r0, #60]"], None),
        (words, &["ldr\tr1, [r2, r0]"], None),
    ];
    for &(build, uses, bad) in cases {
        let mut body: Vec<(u32, &str)> = build
            .iter()
            .chain(uses)
            .copied()
            .enumerate()
            .map(|(n, insn)| (4 * n as u32, insn))
            .collect();
        let end = 4 * body.len() as u32;
        // Calls here do not save lr: only the addresses count.
        body.extend([(end, "bx\tlr"), (0x40, ".word\t0x20006040")]);
        let e = monitor(&body);
        let found: Vec<&str> = e.lines().filter(|l| l.contains("addresses")).collect();
        match bad {
            None => assert!(found.is_empty(), "{body:?}\n{e}"),
            Some(bad) => assert!(
                found.len() == 1 && found[0].contains(&format!("addresses 0x{bad:08x} ")),
                "{body:?}\n{e}"
            ),
        }
    }
}

#[test]
fn an_image_address_has_its_movw_directly_on_the_way() {
    let unknown = "an image address without a movw directly on the way to it";
    let movt = "movt\tr1, #8192";
    let after = |lines: &[(u32, &'static str)]| {
        let mut body = lines.to_vec();
        body.push((0x20, "bx\tlr"));
        body
    };
    for lines in [
        // The taken edge keeps the address of app::CONST.
        vec![
            (0x00, "movw\tr1, #20480"),
            (0x04, "cbz\tr0, 1000000a <x>"),
            (0x06, "movw\tr1, #24640"),
            (0x0a, movt),
        ],
        vec![
            (0x0a, "movw\tr1, #24640"),
            (0x0e, "bl\t10000100 <x>"),
            (0x12, movt),
        ],
        vec![
            (0x0a, "movw\tr1, #24640"),
            (0x0e, "adds\tr1, #4"),
            (0x12, movt),
        ],
        vec![(0x0a, "movw\tr1, #24640"), (0x0e, movt), (0x12, movt)],
        vec![(0x00, "mov\tr1, r2"), (0x04, movt)],
        // Either half of an `ite` may stand.
        vec![
            (0x00, "ite\teq"),
            (0x02, "movweq\tr1, #20480"),
            (0x06, "movwne\tr1, #24640"),
            (0x0a, movt),
        ],
    ] {
        let at = lines.last().unwrap().0;
        let mut body = after(&lines);
        if body[0].0 != 0 {
            body.insert(0, (0, "nop"));
        }
        refused(&body, at, &format!("movt r1, #8192: {unknown}"));
    }
    // The other half of an address of a register, and a pair in one IT block, whose low half
    // does not mix with the one before it.
    accepted(&after(&[(0, "mov\tr1, r2"), (4, "movt\tr1, #16384")]));
    accepted(&after(&[
        (0x00, "movw\tr1, #20480"),
        (0x04, "cmp\tr2, #0"),
        (0x06, "itt\tne"),
        (0x08, "movwne\tr1, #24640"),
        (0x0c, "movtne\tr1, #8192"),
    ]));
}

#[test]
fn a_literal_is_a_word_of_the_function() {
    let reads = "reads pc other than to load a literal of the function";
    for insn in [
        // The word of another function, of a table, none, and other uses of pc.
        "ldr\tr0, [pc, #320]",
        "ldr.w\tr0, [pc, #-4]",
        "ldr\tr0, [pc, #8]",
        "ldrb.w\tr0, [pc, #4]",
        "add\tr0, pc, #4",
        "adr\tr0, 10000008",
        "ldr.w\tr0, [pc, r1]",
    ] {
        refused(
            &[(0, insn), (4, "bx\tlr"), (8, ".word\t0x00000001")],
            0,
            &format!("{} {reads}", insn.replace('\t', " ")),
        );
    }
    refused(
        &[
            (0x00, "ldr\tr0, [pc, #4]"),
            (0x02, "nop"),
            (0x04, "tbh\t[pc, r0, lsl #1]"),
            (0x08, ".word\t0x00020002"),
            (0x0c, "bx\tlr"),
        ],
        0,
        &format!("ldr r0, [pc, #4] {reads}"),
    );
    // A negative offset, back to a word before the load.
    accepted(&[
        (0x00, "b.n\t10000008 <x>"),
        (0x02, "nop"),
        (0x04, ".word\t0x20006040"),
        (0x08, "ldr.w\tr0, [pc, #-8]"),
        (0x0c, "bx\tlr"),
    ]);
}

/// The resident statics [`Data`] finds.
fn resident_names(image: &Image<'_>) -> Vec<String> {
    let data = Data::new(image, &mut Vec::new());
    data.resident.iter().map(|s| s.name.clone()).collect()
}

#[test]
fn a_resident_static_has_its_name_and_section() {
    // As the symbol table spells a static that the optimizer split.
    let split = crate::hot_exits::demangle("_RNvNtNtCsIc9UKNfyQk_7rp1_hal6safety2io8BACKSTOP.0");
    let mut i = image(&[], "");
    let found = resident_names(&i);
    assert_eq!(found.len(), 4, "{found:?}");
    i.statics.push(function(0x1000_2010, 0x1000_2018, &split));
    i.statics.push(function(
        0x1000_2020,
        0x1000_2024,
        "safe_outputs::probe::DUE.0",
    ));
    assert_eq!(resident_names(&i).len(), 6);
    // Another path, another section, partly outside its section, and a spelling like the table's.
    for (start, name) in [
        (0x2000_60a0, "app::io::WORDS"),
        (0x2000_60a0, "app::rp1_hal::safety::io::WORDS"),
        (0x2000_60a0, "app::rp1::safety::TABLE2"),
        (0x2000_60a0, "rp1_hal::safety::io::MONITOR"),
        (0x2000_60fe, "rp1_hal::safety::io::WORDS"),
        (0x2000_5010, "rp1_hal::safety::io::WORDS"),
        (0x2000_5010, "app::rp1::safety::TABLE.0"),
    ] {
        i.statics.push(function(start, start + 4, name));
        assert_eq!(resident_names(&i).len(), 6, "{name}");
        i.statics.pop();
    }
}

#[test]
fn the_table_is_in_shared_sram_and_points_into_its_rows() {
    let mut f = roots();
    f.push(function(0x2000_0100, 0x2000_0110, "gate"));
    f.push(function(0x2000_0200, 0x2000_0210, "tail"));
    let text = format!("{ROOTS}{CALLEES}");
    assert!(check(true, Some(&image(&f, &text))).is_ok());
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
        e.contains("app::rp1::safety::TABLE at 0x20005010..0x2000501c is not in .shared"),
        "{e}"
    );
    // No word points into the rows.
    let mut none = GOOD_TABLE;
    none[4..8].fill(0);
    let mut i = image(&f, &text);
    i.shared = &none;
    let e = error(&i);
    assert!(
        e.contains("no word of app::rp1::safety::TABLE points into app::rp1::safety::OUTPUTS"),
        "{e}"
    );
    // Rows that end outside .shared, overlap the table or belong to another module; two tables.
    let mut i = image(&f, &text);
    i.statics[2].end = 0x2000_6114;
    let e = error(&i);
    assert!(
        e.contains("app::rp1::safety::OUTPUTS at 0x20006020..0x20006114 is not in .shared"),
        "{e}"
    );
    for (start, name) in [
        (0x2000_6008, "app::rp1::safety::OUTPUTS"),
        (0x2000_6020, "other::rp1::safety::OUTPUTS"),
    ] {
        let mut i = image(&f, &text);
        i.statics[2] = function(start, start + 0x18, name);
        let e = error(&i);
        assert!(e.contains("are not two statics of one module"), "{e}");
    }
    let mut i = image(&f, &text);
    i.statics.push(function(
        0x2000_60a0,
        0x2000_60ac,
        "other::rp1::safety::TABLE",
    ));
    let e = error(&i);
    assert!(
        e.contains("expected one static rp1::safety::TABLE, found 2"),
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
        "{}{thunk}{CALLEES}",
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
    // Anything else under a thunk's name, and a jump to an even address.
    for odd in [
        text.replace("bx\tip", "bx\tr0"),
        text.replace("#257\t@ 0x101", "#256\t@ 0x100"),
    ] {
        let e = error(&image(&f, &odd));
        assert!(e.contains("is not a movw/movt/bx ip thunk"), "{e}");
    }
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
        "{}{thunk}{CALLEES}",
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
        e.contains("0x10000002: bl to 0x10000200, where thunk __Thumbv7ABSLongThunk_gate overlaps _RNvCs_alias"),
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
/// reaches, those not resident, the instructions that address data that is not resident, and
/// those that lower sp outside a prologue. `lab/safe-outputs/test_static_check_agreement.py` runs the lab check on the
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
    pub frame: BTreeSet<u32>,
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
        frame: BTreeSet::new(),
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
            "expect" if words[0] == "frame" => {
                f.frame.insert(hex(words[1]));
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
/// the data its terminal hook reads from `.rodata`. Two of its functions set up their frame
/// after a branch, a shape the check does not read.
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
        let (mut data, mut frame) = (BTreeSet::new(), BTreeSet::new());
        for e in &walk.errors {
            let at = u32::from_str_radix(&e[2..10], 16).unwrap();
            if e.contains("not a resident static") {
                data.insert(at);
            } else {
                assert!(e.contains("outside a prologue"), "{}: {e}", f.image);
                frame.insert(at);
            }
        }
        assert_eq!(data, f.data, "{}: {:?}", f.image, walk.errors);
        assert_eq!(frame, f.frame, "{}: {:?}", f.image, walk.errors);
        assert_eq!(walk.reached.len(), f.reached, "{}", f.image);
        let outside: BTreeSet<String> = walk.outside.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(outside, f.outside, "{}", f.image);
        assert_eq!(
            check(true, Some(&image)).is_ok(),
            walk.errors.is_empty() && f.outside.is_empty(),
            "{}",
            f.image
        );
    }
}
