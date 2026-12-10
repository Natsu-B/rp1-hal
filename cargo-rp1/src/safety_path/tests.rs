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
/// resident text 0x2000_0000..0x2000_1000.
fn image<'a>(functions: &[Function], disassembly: &'a str) -> Image<'a> {
    Image {
        functions: functions.to_vec(),
        disassembly,
        systick_vectors: [0x1000_0001, 0x1000_0101],
        resident_isram: 0x1000_0000..0x1000_0400,
        resident_text: 0x2000_0000..0x2000_1000,
    }
}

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

/// Sections, the two SysTick vectors, `nm -S` lines, `objdump -d` lines and the expected walk of
/// a real image. `lab/safe-outputs/test_static_check_agreement.py` runs the lab check on the
/// same files and expects the same.
pub(crate) struct Fixture {
    pub image: String,
    pub vectors: [u32; 2],
    pub functions: Vec<Function>,
    pub isram: Range<u32>,
    pub text: Range<u32>,
    pub disassembly: String,
    pub reached: usize,
    pub outside: BTreeSet<String>,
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
        isram: 0..0,
        text: 0..0,
        disassembly: String::new(),
        reached: 0,
        outside: BTreeSet::new(),
    };
    let mut marks = BTreeMap::new();
    let hex = |s: &str| u32::from_str_radix(s, 16).unwrap();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("# ") {
            part = p;
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        match part {
            "vectors" => f.vectors = [hex(words[0]), hex(words[1])],
            "symbols" if words.len() == 4 => {
                let start = hex(words[0]) & !1;
                f.functions
                    .push(function(start, start + hex(words[1]), words[3]));
            }
            "symbols" => {
                marks.insert(words[2].to_string(), hex(words[0]));
            }
            "disassembly" => {
                f.disassembly.push_str(line);
                f.disassembly.push('\n');
            }
            "expect" if words[0] == "reached" => f.reached = words[1].parse().unwrap(),
            "expect" => {
                f.outside.insert(words[1].to_string());
            }
            _ => {}
        }
    }
    f.isram = marks["__rp1_resident_isram"]..marks["__rp1_resident_isram_end"];
    f.text = marks["__rp1_resident_text"]..marks["__rp1_resident_text_end"];
    f
}

/// The release images pass and the "z" image fails with the two functions the lab check names.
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
            disassembly: &f.disassembly,
            systick_vectors: f.vectors,
            resident_isram: f.isram.clone(),
            resident_text: f.text.clone(),
        };
        let walk = walk(&image);
        assert!(walk.errors.is_empty(), "{}: {:?}", f.image, walk.errors);
        assert_eq!(walk.reached.len(), f.reached, "{}", f.image);
        let outside: BTreeSet<String> = walk.outside.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(outside, f.outside, "{}", f.image);
        assert_eq!(
            check(true, Some(&image)).is_ok(),
            f.outside.is_empty(),
            "{}",
            f.image
        );
    }
}
