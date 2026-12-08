//! Fixtures in the form `objdump -d --no-show-raw-insn` prints them.
use super::*;

const ISRAM: Range<u32> = 0x1000_0000..0x1000_2000;

/// Callees in shared SRAM: three that return and one that never does.
const OUTSIDE: &str = "
20000000 <slow>:
20000000:\tbx\tlr

20000010 <cold_hot>:
20000010:\tbx\tlr

20000020 <rare>:
20000020:\tbx\tlr

20000030 <panic>:
20000030:\tb.n\t20000030 <panic>
";

/// The functions of a fixture: from each header to the next one or past the last instruction.
fn functions(text: &str) -> Vec<Function> {
    let mut functions: Vec<(String, u32, u32)> = Vec::new();
    for line in text.lines() {
        if let Some(head) = line.trim_end().strip_suffix(">:") {
            let (address, name) = head.split_once(" <").unwrap();
            let address = u32::from_str_radix(address, 16).unwrap();
            functions.push((name.to_string(), address, address));
        } else if let Some((address, _)) = line.trim().split_once(':')
            && let Ok(address) = u32::from_str_radix(address, 16)
        {
            functions.last_mut().unwrap().2 = address + 4;
        }
    }
    let starts: Vec<u32> = functions.iter().map(|f| f.1).collect();
    functions
        .into_iter()
        .map(|(name, start, end)| {
            let next = starts.iter().copied().filter(|&s| s > start).min();
            Function {
                name,
                range: start..next.map_or(end, |n| n.min(end)),
            }
        })
        .collect()
}

fn run(text: &str, handlers: &[u32], words: &[(u32, u32)]) -> Result<HotExits> {
    let text = format!("{text}{OUTSIDE}");
    analyse(
        &Program::new(&text),
        &functions(&text),
        ISRAM,
        &handlers.iter().copied().collect(),
        |a| words.iter().find(|(w, _)| *w == a).map(|(_, v)| *v),
    )
}

/// (function, callee, via) of each direct hot exit.
fn direct(exits: &HotExits) -> Vec<(&str, &str, Option<&str>)> {
    exits
        .direct
        .iter()
        .map(|e| {
            let callee = e.callee.as_deref().unwrap();
            (e.function.as_str(), callee, e.via.as_deref())
        })
        .collect()
}

/// A call on every iteration is a hot exit; one behind a branch, one behind an IT condition and
/// one before the loop are not.
#[test]
fn only_a_call_on_every_iteration_is_hot() {
    let text = "
10000000 <spin>:
10000000:\tpush\t{r4, lr}
10000002:\tbl\t20000000 <slow>
10000006:\tldr\tr0, [r4, #0]
10000008:\tbl\t20000010 <cold_hot>
1000000c:\tcmp\tr0, #0
1000000e:\tbeq.n\t10000014 <spin+0x14>
10000010:\tbl\t20000020 <rare>
10000014:\tit\tne
10000016:\tblne\t20000020 <rare>
1000001a:\tb.n\t10000006 <spin+0x6>
";
    let exits = run(text, &[], &[]).unwrap();
    assert_eq!(direct(&exits), [("spin", "cold_hot", None)]);
    assert_eq!(exits.direct[0].site, 0x1000_0008);
    assert_eq!(exits.direct[0].context, Context::Loop(0x1000_0006));
    assert!(exits.indirect.is_empty());
    assert_eq!(
        exits.direct[0].line(),
        "spin -> cold_hot (call at 0x10000008; every iteration of the loop at 0x10000006)"
    );
}

/// A loop with a second latch that bypasses the call: not every iteration runs it.
#[test]
fn a_call_that_one_latch_bypasses_is_not_hot() {
    let text = "
10000000 <two_latches>:
10000000:\tcbz\tr0, 10000008 <two_latches+0x8>
10000002:\tbl\t20000010 <cold_hot>
10000006:\tb.n\t10000000 <two_latches>
10000008:\tadds\tr0, #1
1000000a:\tb.n\t10000000 <two_latches>
";
    assert!(run(text, &[], &[]).unwrap().direct.is_empty());
}

/// Through a long-branch thunk the callee is the thunk's target.
#[test]
fn a_call_through_a_veneer_is_attributed_to_its_target() {
    let text = "
10000100 <veneer_loop>:
10000100:\tbl\t10000110 <__Thumbv7ABSLongThunk_cold_hot>
10000104:\tb.n\t10000100 <veneer_loop>

10000110 <__Thumbv7ABSLongThunk_cold_hot>:
10000110:\tmovw\tip, #17\t@ 0x11
10000114:\tmovt\tip, #8192\t@ 0x2000
10000118:\tbx\tip
";
    assert_eq!(
        direct(&run(text, &[], &[]).unwrap()),
        [("veneer_loop", "cold_hot", None)]
    );
}

/// An ISRAM callee's tail call leaves ISRAM on every invocation of the callee.
#[test]
fn a_tail_call_of_an_isram_callee_is_hot() {
    let text = "
10000200 <tail_loop>:
10000200:\tbl\t10000208 <tail_helper>
10000204:\tb.n\t10000200 <tail_loop>

10000208 <tail_helper>:
10000208:\tldr\tr0, [r0, #0]
1000020a:\tb.w\t20000010 <cold_hot>
";
    let exits = run(text, &[], &[]).unwrap();
    assert_eq!(
        direct(&exits),
        [("tail_loop", "cold_hot", Some("tail_helper"))]
    );
    assert_eq!(exits.direct[0].site, 0x1000_020a);
}

/// Calls two ISRAM functions deep are attributed to the loop; the callee's conditional call
/// is not.
#[test]
fn calls_of_nested_isram_callees_are_attributed_to_the_loop() {
    let text = "
10000300 <nest_loop>:
10000300:\tbl\t10000308 <outer>
10000304:\tb.n\t10000300 <nest_loop>

10000308 <outer>:
10000308:\tpush\t{r7, lr}
1000030a:\tcbz\tr0, 10000310 <outer+0x8>
1000030c:\tbl\t20000020 <rare>
10000310:\tbl\t10000318 <inner>
10000314:\tpop\t{r7, pc}

10000318 <inner>:
10000318:\tpush\t{r7, lr}
1000031a:\tbl\t20000000 <slow>
1000031e:\tpop\t{r7, pc}
";
    let exits = run(text, &[], &[]).unwrap();
    assert_eq!(direct(&exits), [("nest_loop", "slow", Some("outer"))]);
    assert_eq!(
        exits.direct[0].line(),
        "nest_loop -> slow (call at 0x1000031a in outer; every iteration of the loop at 0x10000300)"
    );
}

/// A handler's call before its first branch runs on every entry; the same function is no root
/// when it is not a handler.
#[test]
fn a_handler_call_on_every_entry_is_hot() {
    let text = "
10000400 <handler>:
10000400:\tpush\t{r7, lr}
10000402:\tbl\t20000010 <cold_hot>
10000406:\tcbz\tr0, 1000040c <handler+0xc>
10000408:\tbl\t20000020 <rare>
1000040c:\tpop\t{r7, pc}
";
    let exits = run(text, &[0x1000_0400], &[]).unwrap();
    assert_eq!(direct(&exits), [("handler", "cold_hot", None)]);
    assert_eq!(exits.direct[0].context, Context::Handler);
    assert!(run(text, &[], &[]).unwrap().direct.is_empty());
}

/// A call that cannot return ends its path: the code after it is no second latch.
#[test]
fn a_call_that_never_returns_ends_its_path() {
    let text = "
10000500 <checked_loop>:
10000500:\tcbz\tr0, 1000050a <checked_loop+0xa>
10000502:\tbl\t20000010 <cold_hot>
10000506:\tb.n\t10000500 <checked_loop>
10000508:\tnop
1000050a:\tbl\t20000030 <panic>
1000050e:\tb.n\t10000500 <checked_loop>
";
    assert_eq!(
        direct(&run(text, &[], &[]).unwrap()),
        [("checked_loop", "cold_hot", None)]
    );
    // If the callee returned, the path through it would bypass the call.
    let returning = text.replace("20000030 <panic>", "20000020 <rare>");
    assert!(run(&returning, &[], &[]).unwrap().direct.is_empty());
}

/// An indirect call is counted apart, with no callee.
#[test]
fn indirect_calls_are_counted_apart() {
    let text = "
10000600 <dyn_loop>:
10000600:\tldr\tr3, [r0, #0]
10000602:\tblx\tr3
10000604:\tb.n\t10000600 <dyn_loop>
";
    let exits = run(text, &[], &[]).unwrap();
    assert!(exits.direct.is_empty());
    assert_eq!(exits.indirect.len(), 1);
    assert_eq!(exits.indirect[0].callee, None);
    assert!(exits.indirect[0].line().contains("-> (indirect)"));
}

/// A `tbb` whose index has no proven bound is decoded from the table layout: entries up to the
/// first case, the alignment byte pointing back into the table ends it.
#[test]
fn a_table_branch_is_decoded() {
    let text = "
10000700 <switch_loop>:
10000700:\tldrb\tr1, [r0, #0]
10000702:\tnop
10000704:\ttbb\t[pc, r1]
10000708:\t.word\t0x00060402
1000070c:\tb.n\t10000718 <switch_loop+0x18>
1000070e:\tnop
10000710:\tbl\t20000020 <rare>
10000714:\tb.n\t10000718 <switch_loop+0x18>
10000716:\tnop
10000718:\tbl\t20000010 <cold_hot>
1000071c:\tb.n\t10000700 <switch_loop>
";
    let table = [(0x1000_0708, 0x0006_0402)];
    assert_eq!(
        direct(&run(text, &[], &table).unwrap()),
        [("switch_loop", "cold_hot", None)]
    );
    // A case that skips the join: the call is no longer on every iteration.
    let skip = text.replace(
        "10000714:\tb.n\t10000718 <switch_loop+0x18>",
        "10000714:\tb.n\t10000700 <switch_loop>",
    );
    assert!(run(&skip, &[], &table).unwrap().direct.is_empty());
    // An entry outside the function cannot be decoded.
    let error = run(text, &[], &[(0x1000_0708, 0x0006_04ff)]).unwrap_err();
    assert!(
        error.to_string().contains("switch_loop: table branch"),
        "{error}"
    );
}

/// Control flow the analysis cannot decode is an error that names the function, even when no
/// call is in sight; code that cannot be reached is not decoded.
#[test]
fn undecodable_control_flow_is_refused() {
    for (body, reason) in [
        ("10000800:\tmov\tpc, r1", "computed jump at 0x10000800"),
        ("10000800:\tldr\tpc, [r1, #0]", "computed jump"),
        ("10000800:\ttbb\t[r2, r1]", "table branch"),
        (
            "10000800:\tb.n\t10000801 <odd+0x1>",
            "middle of an instruction",
        ),
        ("10000800:\tadds\tr0, #1", "falls through its end"),
    ] {
        let text = format!("\n10000800 <odd>:\n{body}\n");
        let error = run(&text, &[], &[(0x1000_0804, 0)])
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("cannot decode the control flow of ISRAM function odd: ")
                && error.contains(reason),
            "{error}"
        );
    }
    let irreducible = "
10000900 <tangle>:
10000900:\tcbz\tr0, 10000906 <tangle+0x6>
10000902:\tadds\tr0, #1
10000904:\tb.n\t10000906 <tangle+0x6>
10000906:\tsubs\tr0, #1
10000908:\tbne.n\t10000902 <tangle+0x2>
1000090a:\tbx\tlr
";
    let error = run(irreducible, &[], &[]).unwrap_err().to_string();
    assert!(error.contains("tangle: irreducible"), "{error}");
    let unreachable = "
10000a00 <padded>:
10000a00:\tbx\tlr
10000a02:\tnop
";
    assert!(run(unreachable, &[], &[]).is_ok());
    // A thunk whose target is not proven.
    let thunk = "
10000b00 <__Thumbv7ABSLongThunk_x>:
10000b00:\tldr\tip, [r0, #0]
10000b02:\tbx\tip
";
    let error = run(thunk, &[], &[]).unwrap_err().to_string();
    assert!(error.contains("thunk target not proven"), "{error}");
}

#[test]
fn names_are_demangled_without_hashes() {
    assert_eq!(
        demangle("_RNvNtCs2Ki2kZb1Zp4_12safe_outputs5probe11record_tick"),
        "safe_outputs::probe::record_tick"
    );
    assert_eq!(demangle("__rp1_p0_SysTick"), "__rp1_p0_SysTick");
}
