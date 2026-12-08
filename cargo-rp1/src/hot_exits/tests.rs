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

/// The mapping symbols an assembler emits for a fixture: `$d` where data lines start, `$t`
/// where instructions follow them.
fn mapping(text: &str) -> Mapping {
    let mut mapping = Mapping::new();
    let mut data = false;
    for line in text.lines() {
        let Some((address, rest)) = line.trim().split_once(":\t") else {
            continue;
        };
        let Ok(address) = u32::from_str_radix(address, 16) else {
            continue;
        };
        let is_data = rest.starts_with('.');
        if is_data != data {
            mapping.insert(address, is_data);
            data = is_data;
        }
    }
    mapping
}

fn run(text: &str, handlers: &[u32], words: &[(u32, u32)]) -> Result<HotExits> {
    analyse_with(text, handlers, 0..0, words)
}

/// `run` with a declared shared-SRAM region (`__scold..__ecold`).
fn run_declared(text: &str, handlers: &[u32], declared: Range<u32>) -> Result<HotExits> {
    analyse_with(text, handlers, declared, &[])
}

fn analyse_with(
    text: &str,
    handlers: &[u32],
    declared: Range<u32>,
    words: &[(u32, u32)],
) -> Result<HotExits> {
    let text = format!("{text}{OUTSIDE}");
    analyse(
        &Program::new(&text),
        &functions(&text),
        ISRAM,
        declared,
        &handlers
            .iter()
            .map(|&h| (h, format!("vector at 0x{h:08x}")))
            .collect(),
        &mapping(&text),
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
        "spin -> cold_hot (call at 0x10000008; every completed iteration of the loop at 0x10000006)"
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
    let exits = run(text, &[], &[]).unwrap();
    assert!(
        exits.direct.is_empty() && exits.candidates.is_empty(),
        "{exits:?}"
    );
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
        "nest_loop -> slow (call at 0x1000031a in outer; every completed iteration of the loop at 0x10000300)"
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
    assert_eq!(
        exits.direct[0].line(),
        "handler -> cold_hot (call at 0x10000402; every entry of the handler that returns)"
    );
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

/// A handler call is on every entry that returns when it dominates every return. A path that
/// skips it and ends abnormally (a call that cannot return, a trap, a loop without an exit) is no
/// entry that returns and does not hide it; a path that skips it and returns does.
#[test]
fn a_handler_call_skipped_only_by_abnormal_ends_is_hot() {
    for skip in [
        "10000c0a:\tbl\t20000030 <panic>",
        "10000c0a:\tudf\t#0",
        "10000c0a:\tb.n\t10000c0a <handler+0xa>",
        "10000c0a:\tbx\tlr",
    ] {
        let text = format!(
            "
10000c00 <handler>:
10000c00:\tcbz\tr0, 10000c0a <handler+0xa>
10000c02:\tbl\t20000010 <cold_hot>
10000c06:\tbx\tlr
10000c08:\tnop
{skip}
"
        );
        let exits = run(&text, &[0x1000_0c00], &[]).unwrap();
        if skip.ends_with("bx\tlr") {
            assert!(exits.direct.is_empty(), "{skip}: {exits:?}");
        } else {
            assert_eq!(direct(&exits), [("handler", "cold_hot", None)], "{skip}");
        }
    }
}

/// A handler that always calls and then traps runs the call on every entry (it cannot return,
/// so the call is judged by where it stops). A loop that can exit, such as a retry loop before
/// the call, does not stop it.
#[test]
fn a_handler_call_before_a_trap_or_after_a_retry_loop_is_hot() {
    let trap = "
10000d00 <trapping>:
10000d00:\tbl\t20000010 <cold_hot>
10000d04:\tudf\t#0
";
    let exits = run(trap, &[0x1000_0d00], &[]).unwrap();
    assert_eq!(direct(&exits), [("trapping", "cold_hot", None)]);
    assert_eq!(exits.direct[0].context, Context::HandlerStops);
    let retry = "
10000d00 <retrying>:
10000d00:\tldr\tr1, [r0, #0]
10000d02:\tldr\tr2, [r0, #0]
10000d04:\tcmp\tr1, r2
10000d06:\tbne.n\t10000d00 <retrying>
10000d08:\tbl\t20000010 <cold_hot>
10000d0c:\tbx\tlr
";
    let exits = run(retry, &[0x1000_0d00], &[]).unwrap();
    assert_eq!(direct(&exits), [("retrying", "cold_hot", None)]);
    assert_eq!(exits.direct[0].context, Context::Handler);
}

/// An ISRAM callee that can trap before its call: the call runs on every invocation that
/// returns, so on every completed loop iteration and on every handler entry that returns.
#[test]
fn a_callee_that_can_stop_before_its_call_is_hot() {
    let callee = "
10000e00 <checked>:
10000e00:\tcbz\tr0, 10000e08 <checked+0x8>
10000e02:\tbl\t20000010 <cold_hot>
10000e06:\tbx\tlr
10000e08:\tudf\t#0
";
    let handler = format!(
        "{callee}
10000e40 <handler>:
10000e40:\tpush\t{{r7, lr}}
10000e42:\tbl\t10000e00 <checked>
10000e46:\tpop\t{{r7, pc}}
"
    );
    assert_eq!(
        direct(&run(&handler, &[0x1000_0e40], &[]).unwrap()),
        [("handler", "cold_hot", Some("checked"))]
    );
    let looping = format!(
        "{callee}
10000e40 <spin>:
10000e40:\tbl\t10000e00 <checked>
10000e44:\tb.n\t10000e40 <spin>
"
    );
    assert_eq!(
        direct(&run(&looping, &[], &[]).unwrap()),
        [("spin", "cold_hot", Some("checked"))]
    );
}

/// `udfeq` traps only when its condition holds: the callee still returns, and the call after
/// it is on every iteration.
#[test]
fn a_conditional_trap_falls_through() {
    let text = "
10000f00 <maybe_trap>:
10000f00:\tit\teq
10000f02:\tudfeq\t#0
10000f04:\tbx\tlr

10000f40 <spin>:
10000f40:\tbl\t10000f00 <maybe_trap>
10000f44:\tbl\t20000010 <cold_hot>
10000f48:\tb.n\t10000f40 <spin>
";
    assert_eq!(
        direct(&run(text, &[], &[]).unwrap()),
        [("spin", "cold_hot", None)]
    );
}

/// A TBB table's last byte may be an entry or the alignment byte after an odd number of
/// entries. With no proven index bound the analysis refuses when the two readings disagree; a
/// bound (`cmp; bhi`, or the clamp `cmp; mov; it hi; movhi`) decides it.
#[test]
fn an_open_table_byte_that_changes_the_result_is_refused() {
    // Entry 0x01 to the case that makes the call, and a byte 0x02 that, as an entry, targets
    // a case that skips it.
    let open = "
10001100 <one_case>:
10001100:\tldrb\tr1, [r0, #0]
10001102:\tnop
10001104:\ttbb\t[pc, r1]
10001108:\t.short\t0x0201
1000110a:\tb.n\t10001110 <one_case+0x10>
1000110c:\tb.n\t10001114 <one_case+0x14>
1000110e:\tnop
10001110:\tbl\t20000010 <cold_hot>
10001114:\tb.n\t10001100 <one_case>
";
    let table = [(0x1000_1108, 0x0000_0201)];
    let error = run(open, &[], &table).unwrap_err().to_string();
    assert!(
        error.contains(
            "one_case: the last byte of the TBB table at 0x10001104 may be an entry or \
             alignment padding, and the result depends on which"
        ),
        "{error}"
    );
    // Without a data mapping symbol at the table, its extent is unknown.
    let text = format!("{open}{OUTSIDE}");
    let error = analyse(
        &Program::new(&text),
        &functions(&text),
        ISRAM,
        0..0,
        &BTreeMap::new(),
        &Mapping::new(),
        |a| table.iter().find(|(w, _)| *w == a).map(|(_, v)| *v),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("table branch without a proven index bound or a data mapping symbol"),
        "{error}"
    );
    let bounded = "
10001100 <one_case>:
10001100:\tldrb\tr1, [r0, #0]
10001102:\tcmp\tr1, #0
10001104:\tbhi.n\t10001112 <one_case+0x12>
10001106:\ttbb\t[pc, r1]
1000110a:\t.short\t0x0201
1000110c:\tb.n\t10001112 <one_case+0x12>
1000110e:\tb.n\t10001116 <one_case+0x16>
10001110:\tnop
10001112:\tbl\t20000010 <cold_hot>
10001116:\tb.n\t10001100 <one_case>
";
    assert_eq!(
        direct(&run(bounded, &[], &[(0x1000_1108, 0x0201_0000)]).unwrap()),
        [("one_case", "cold_hot", None)]
    );
    let clamped = "
10001100 <one_case>:
10001100:\tldrb\tr1, [r0, #0]
10001102:\tcmp\tr1, #0
10001104:\tmov\tr2, r1
10001106:\tit\thi
10001108:\tmovhi\tr2, #0
1000110a:\ttbb\t[pc, r2]
1000110e:\t.short\t0x0201
10001110:\tb.n\t10001116 <one_case+0x16>
10001112:\tb.n\t1000111a <one_case+0x1a>
10001114:\tnop
10001116:\tbl\t20000010 <cold_hot>
1000111a:\tb.n\t10001100 <one_case>
";
    let table = [(0x1000_110c, 0x0201_0000)];
    assert_eq!(
        direct(&run(clamped, &[], &table).unwrap()),
        [("one_case", "cold_hot", None)]
    );
    // The clamp proves nothing when the clamped register is not the compared one.
    let unrelated = clamped.replace("10001104:\tmov\tr2, r1", "10001104:\tmov\tr2, r3");
    assert!(run(&unrelated, &[], &table).is_err());
}

/// When both readings of an open byte give the same result, the table is decoded.
#[test]
fn an_open_table_byte_that_changes_nothing_is_accepted() {
    let text = "
10001200 <two_cases>:
10001200:\tldrb\tr1, [r0, #0]
10001202:\tnop
10001204:\ttbb\t[pc, r1]
10001208:\t.short\t0x0302
1000120a:\tnop
1000120c:\tb.n\t1000120e <two_cases+0xe>
1000120e:\tbl\t20000010 <cold_hot>
10001212:\tb.n\t10001200 <two_cases>
";
    let table = [(0x1000_1208, 0x0000_0302)];
    assert_eq!(
        direct(&run(text, &[], &table).unwrap()),
        [("two_cases", "cold_hot", None)]
    );
}

/// A vector or a call into ISRAM must land on the start of a sized function, even where no
/// loop or handler would look at the call.
#[test]
fn entries_that_are_no_function_start_are_refused() {
    let text = "
10001300 <plain>:
10001300:\tcbz\tr0, 10001306 <plain+0x6>
10001302:\tbl\t10001312 <plain+0x12>
10001306:\tbx\tlr
";
    let error = run(text, &[], &[]).unwrap_err().to_string();
    assert!(
        error.contains("plain: call at 0x10001302 to 0x10001312 in ISRAM, which is not the start"),
        "{error}"
    );
    let error = run(
        "\n10001300 <plain>:\n10001300:\tbx\tlr\n",
        &[0x1000_1302],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("vector at 0x10001302 enters ISRAM at 0x10001302"),
        "{error}"
    );
}

/// Two ISRAM functions that tail-call each other loop through no function's own graph: refused.
#[test]
fn tail_call_cycles_between_isram_functions_are_refused() {
    let text = "
10001400 <ping>:
10001400:\tbl\t20000000 <slow>
10001404:\tb.w\t10001440 <pong>

10001440 <pong>:
10001440:\tb.w\t10001400 <ping>
";
    let error = run(text, &[], &[]).unwrap_err().to_string();
    assert!(
        error.contains("ping: calls form a cycle through ISRAM: ping -> pong -> ping"),
        "{error}"
    );
}

/// Recursion through calls that run every time is refused, whichever handler comes first.
#[test]
fn recursion_through_every_time_calls_is_refused() {
    let functions = "
10001500 <first>:
10001500:\tpush\t{r7, lr}
10001502:\tbl\t20000000 <slow>
10001506:\tbl\t10001540 <second>
1000150a:\tpop\t{r7, pc}

10001540 <second>:
10001540:\tpush\t{r7, lr}
10001542:\tbl\t10001500 <first>
10001546:\tpop\t{r7, pc}
";
    for (a, b) in [("first", "second"), ("second", "first")] {
        let text = format!(
            "{functions}
10001580 <enter_{a}>:
10001580:\tpush\t{{r7, lr}}
10001582:\tbl\t{} <{a}>
10001586:\tpop\t{{r7, pc}}

100015c0 <enter_{b}>:
100015c0:\tpush\t{{r7, lr}}
100015c2:\tbl\t{} <{b}>
100015c6:\tpop\t{{r7, pc}}
",
            if a == "first" { "10001500" } else { "10001540" },
            if b == "first" { "10001500" } else { "10001540" },
        );
        let error = run(&text, &[0x1000_1580, 0x1000_15c0], &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("first: calls form a cycle through ISRAM: first -> second -> first"),
            "{a} {b}: {error}"
        );
    }
}

/// Shared-SRAM code that calls or branches into the middle of an ISRAM function, directly or
/// through a long-branch thunk, is refused.
#[test]
fn shared_sram_transfers_into_an_isram_function_body_are_refused() {
    let isram = "
10001600 <body>:
10001600:\tbl\t20000000 <slow>
10001604:\tb.n\t10001600 <body>
";
    for (caller, how) in [
        (
            "20000100 <dispatch>:\n20000100:\tbl\t10001604 <body+0x4>\n20000104:\tbx\tlr\n",
            "call at 0x20000100 in shared-SRAM function dispatch to 0x10001604",
        ),
        (
            "20000100 <__Thumbv7ABSLongThunk_body>:\n20000100:\tmovw\tip, #5637\n20000104:\tmovt\tip, #4096\n20000108:\tbx\tip\n",
            "branch at 0x20000108 in shared-SRAM function __Thumbv7ABSLongThunk_body to 0x10001604",
        ),
    ] {
        let text = format!("{isram}\n{caller}");
        let error = run(&text, &[], &[]).unwrap_err().to_string();
        assert!(error.contains(how), "{error}");
    }
    let entry = format!(
        "{isram}\n20000100 <dispatch>:\n20000100:\tbl\t10001600 <body>\n20000104:\tbx\tlr\n"
    );
    assert!(run(&entry, &[], &[]).is_ok());
}

#[test]
fn names_are_demangled_without_hashes() {
    assert_eq!(
        demangle("_RNvNtCs2Ki2kZb1Zp4_12safe_outputs5probe11record_tick"),
        "safe_outputs::probe::record_tick"
    );
    assert_eq!(demangle("__rp1_p0_SysTick"), "__rp1_p0_SysTick");
}

/// A handler is judged by its normal returns only: a bounds check that can panic or trap
/// before the call, or an ISRAM helper with such a branch, does not hide the call.
#[test]
fn an_abnormal_end_before_a_handler_call_does_not_hide_it() {
    let checked = "
10000400 <handler>:
10000400:\tpush\t{r7, lr}
10000402:\tcmp\tr0, #4
10000404:\tbcs.n\t1000040c <handler+0xc>
10000406:\tbl\t20000010 <cold_hot>
1000040a:\tpop\t{r7, pc}
1000040c:\tbl\t20000030 <panic>
";
    let trapping = checked.replace("bl\t20000030 <panic>", "udf\t#254");
    let helper = "
10000400 <handler>:
10000400:\tpush\t{r7, lr}
10000402:\tbl\t10000500 <helper>
10000406:\tbl\t20000010 <cold_hot>
1000040a:\tpop\t{r7, pc}

10000500 <helper>:
10000500:\tcmp\tr0, #4
10000502:\tbcs.n\t10000506 <helper+0x6>
10000504:\tbx\tlr
10000506:\tbl\t20000030 <panic>
";
    for text in [checked, &trapping, helper] {
        let exits = run(text, &[0x1000_0400], &[]).unwrap();
        assert_eq!(direct(&exits), [("handler", "cold_hot", None)], "{text}");
        assert_eq!(exits.direct[0].context, Context::Handler);
    }
}

/// An indirect call on every handler entry is a hot indirect call.
#[test]
fn an_indirect_call_on_every_handler_entry_is_counted() {
    let text = "
10000400 <handler>:
10000400:\tpush\t{r7, lr}
10000402:\tldr\tr3, [r0, #0]
10000404:\tblx\tr3
10000406:\tpop\t{r7, pc}
";
    let exits = run(text, &[0x1000_0400], &[]).unwrap();
    assert!(exits.direct.is_empty());
    assert_eq!(exits.indirect.len(), 1);
    assert_eq!(exits.indirect[0].context, Context::Handler);
}

/// A loop whose back edges other than those the call dominates are taken before the call, or
/// only wait, runs the call on every iteration through the back edges it dominates. The graph
/// cannot tell a wait for an event from a counter, so these are candidates, counted apart.
/// The same loop with its own wait head is a hot exit; a bypass that does work is neither.
#[test]
fn calls_on_every_iteration_through_a_back_edge_are_candidates() {
    let shared = "
10000000 <service>:
10000000:\tldr\tr0, [r4, #0]
10000002:\tcmp\tr0, #0
10000004:\tbeq.n\t10000000 <service>
10000006:\tbl\t20000010 <cold_hot>
1000000a:\tb.n\t10000000 <service>
";
    let exits = run(shared, &[], &[]).unwrap();
    assert!(exits.direct.is_empty() && exits.indirect.is_empty());
    assert_eq!(exits.candidates.len(), 1);
    assert_eq!(exits.candidates[0].callee.as_deref(), Some("cold_hot"));
    assert_eq!(
        exits.candidates[0].context,
        Context::Candidate {
            head: 0x1000_0000,
            latch: 0x1000_000a
        }
    );
    assert_eq!(
        exits.candidates[0].line(),
        "service -> cold_hot (call at 0x10000006; candidate: every iteration of the loop at \
         0x10000000 through the back edge at 0x1000000a, whose other back edges are taken \
         before the call or only wait)"
    );
    // The retry arm after the readiness branch: `wfe` and the branch back.
    let split = "
10000000 <service>:
10000000:\tldr\tr0, [r4, #0]
10000002:\tcbnz\tr0, 10000008 <service+0x8>
10000004:\twfe
10000006:\tb.n\t10000000 <service>
10000008:\tbl\t20000010 <cold_hot>
1000000c:\tb.n\t10000000 <service>
";
    let exits = run(split, &[], &[]).unwrap();
    assert!(exits.direct.is_empty());
    assert_eq!(
        exits
            .candidates
            .iter()
            .map(|e| e.context)
            .collect::<Vec<_>>(),
        [Context::Candidate {
            head: 0x1000_0000,
            latch: 0x1000_000c
        }]
    );
    // A counter: the call runs once per 255 turns of the inner back edge, and is a candidate
    // all the same.
    let counter = "
10000000 <periodic>:
10000000:\tsubs\tr4, #1
10000002:\tbne.n\t10000000 <periodic>
10000004:\tmovs\tr4, #255
10000006:\tbl\t20000010 <cold_hot>
1000000a:\tb.n\t10000000 <periodic>
";
    let exits = run(counter, &[], &[]).unwrap();
    assert!(exits.direct.is_empty());
    assert_eq!(exits.candidates.len(), 1);
    // A retry arm that does work is a bypass.
    let working = split.replace("10000004:\twfe", "10000004:\tadds\tr5, #1");
    let exits = run(&working, &[], &[]).unwrap();
    assert!(
        exits.direct.is_empty() && exits.candidates.is_empty(),
        "{exits:?}"
    );
    let separate = "
10000000 <service>:
10000000:\tnop
10000002:\tldr\tr0, [r4, #0]
10000004:\tcmp\tr0, #0
10000006:\tbeq.n\t10000002 <service+0x2>
10000008:\tbl\t20000010 <cold_hot>
1000000c:\tb.n\t10000000 <service>
";
    let exits = run(separate, &[], &[]).unwrap();
    assert_eq!(direct(&exits), [("service", "cold_hot", None)]);
    assert!(exits.candidates.is_empty());
}

/// A handler that cannot return is judged by where it stops: a trap, a call that cannot
/// return, the taken edge of a conditional trap, or a loop that never ends. A call before a
/// park loop runs on every entry; a conditional trap before a call means it does not.
#[test]
fn a_handler_that_cannot_return_is_judged_by_where_it_stops() {
    let park = "
10000400 <handler>:
10000400:\tpush\t{r7, lr}
10000402:\tbl\t20000010 <cold_hot>
10000406:\twfe
10000408:\tb.n\t10000406 <handler+0x6>
";
    let exits = run(park, &[0x1000_0400], &[]).unwrap();
    assert_eq!(direct(&exits), [("handler", "cold_hot", None)]);
    assert_eq!(exits.direct[0].context, Context::HandlerStops);
    assert_eq!(
        exits.direct[0].line(),
        "handler -> cold_hot (call at 0x10000402; every entry of the handler, on every path to \
         where it stops: it cannot return)"
    );
    let trap_first = "
10000400 <handler>:
10000400:\tcmp\tr0, #0
10000402:\tit\teq
10000404:\tudfeq\t#0
10000406:\tbl\t20000010 <cold_hot>
1000040a:\tudf\t#1
";
    let exits = run(trap_first, &[0x1000_0400], &[]).unwrap();
    assert!(exits.direct.is_empty(), "{exits:?}");
    // The park loop reached without the call.
    let skipped = "
10000400 <handler>:
10000400:\tcbz\tr0, 10000406 <handler+0x6>
10000402:\tbl\t20000010 <cold_hot>
10000406:\twfe
10000408:\tb.n\t10000406 <handler+0x6>
";
    assert!(run(skipped, &[0x1000_0400], &[]).unwrap().direct.is_empty());
}

/// A conditional tail call that is the only way to return runs on every entry that returns;
/// a fall-through that can return as well is a bypass.
#[test]
fn a_conditional_tail_that_is_the_only_return_is_hot() {
    let indirect = "
10000400 <handler>:
10000400:\tldr\tr3, [r0, #0]
10000402:\tcmp\tr3, #0
10000404:\tit\tne
10000406:\tbxne\tr3
10000408:\tudf\t#0
";
    let exits = run(indirect, &[0x1000_0400], &[]).unwrap();
    assert_eq!(exits.indirect.len(), 1, "{exits:?}");
    assert_eq!(exits.indirect[0].site, 0x1000_0406);
    assert_eq!(exits.indirect[0].context, Context::Handler);
    let bypass = indirect.replace("10000408:\tudf\t#0", "10000408:\tbx\tlr");
    let exits = run(&bypass, &[0x1000_0400], &[]).unwrap();
    assert!(exits.indirect.is_empty(), "{exits:?}");
    let veneer = "
10000400 <handler>:
10000400:\tcmp\tr0, #0
10000402:\tbne.w\t10000410 <__Thumbv7ABSLongThunk_cold_hot>
10000406:\tudf\t#0

10000410 <__Thumbv7ABSLongThunk_cold_hot>:
10000410:\tmovw\tip, #17\t@ 0x11
10000414:\tmovt\tip, #8192\t@ 0x2000
10000418:\tbx\tip
";
    let exits = run(veneer, &[0x1000_0400], &[]).unwrap();
    assert_eq!(direct(&exits), [("handler", "cold_hot", None)]);
    // The same through an ISRAM callee, from a loop.
    let callee = format!(
        "{}
10000500 <spin>:
10000500:\tbl\t10000400 <handler>
10000504:\tb.n\t10000500 <spin>
",
        veneer
    );
    let exits = run(&callee, &[], &[]).unwrap();
    assert_eq!(direct(&exits), [("spin", "cold_hot", Some("handler"))]);
}

/// A vector handler outside ISRAM is counted, unless it is in the declared shared-SRAM region
/// (`#[interrupt(.., sram)]`, `#[resident]`, `#[cold]`) or cannot return; those are listed as
/// not counted.
#[test]
fn handlers_outside_isram_are_reported() {
    let text = "
10000000 <unused>:
10000000:\tbx\tlr
";
    let counted = |exits: &HotExits| exits.counted_handlers().count();
    let exits = run(text, &[0x2000_0010], &[]).unwrap();
    assert_eq!(counted(&exits), 1);
    assert_eq!(exits.handlers[0].function, "cold_hot");
    assert_eq!(
        exits.kinds()[3].1,
        ["cold_hot at 0x20000010 (vector at 0x20000010)"]
    );
    let exits = run_declared(text, &[0x2000_0010], 0x2000_0000..0x2000_0020).unwrap();
    assert_eq!(counted(&exits), 0);
    assert_eq!(
        exits.handlers[0].line(),
        "declared shared-SRAM handler, not counted: cold_hot at 0x20000010 (vector at 0x20000010)"
    );
    // `panic` (`b.n` to itself) parks: only waits and branches.
    let exits = run(text, &[0x2000_0030], &[]).unwrap();
    assert_eq!(counted(&exits), 0);
    assert_eq!(exits.handlers[0].kind, HandlerKind::Park);
    // rp1-rt's park handler as compiled: frame setup, then `wfe` in a loop.
    let parks = "
20000100 <__rp1_default>:
20000100:\tpush\t{r7, lr}
20000102:\tmov\tr7, sp
20000104:\twfe
20000106:\tb.n\t20000104 <__rp1_default+0x4>
";
    let exits = run(&format!("{text}{parks}"), &[0x2000_0100], &[]).unwrap();
    assert_eq!(counted(&exits), 0);
    assert_eq!(
        exits.handlers[0].line(),
        "park handler, not counted: __rp1_default at 0x20000100 (vector at 0x20000100)"
    );
    // A handler that never returns but serves events from shared SRAM is counted.
    let serves = "
20000100 <serve>:
20000100:\twfe
20000102:\tbl\t20000000 <slow>
20000106:\tb.n\t20000100 <serve>
";
    let exits = run(&format!("{text}{serves}"), &[0x2000_0100], &[]).unwrap();
    assert_eq!(counted(&exits), 1);
    assert_eq!(exits.handlers[0].kind, HandlerKind::Counted);
}

/// Recursion through an ISRAM function is refused, conditional or not, also when it passes
/// through shared SRAM: each level is a turn of a loop that no function's own graph contains.
#[test]
fn recursion_through_isram_is_refused() {
    let conditional = "
10000000 <walk>:
10000000:\tpush\t{r4, lr}
10000002:\tbl\t20000010 <cold_hot>
10000006:\tcbz\tr0, 1000000c <walk+0xc>
10000008:\tbl\t10000000 <walk>
1000000c:\tpop\t{r4, pc}
";
    let error = run(conditional, &[], &[]).unwrap_err().to_string();
    assert!(
        error.contains("walk: calls form a cycle through ISRAM: walk -> walk"),
        "{error}"
    );
    let through_shared = "
10000000 <f>:
10000000:\tldr\tr0, [r0, #0]
10000002:\tb.w\t20000100 <g>

20000100 <g>:
20000100:\tcbz\tr0, 20000106 <g+0x6>
20000102:\tb.w\t10000000 <f>
20000106:\tbx\tlr
";
    let error = run(through_shared, &[], &[]).unwrap_err().to_string();
    assert!(
        error.contains("f: calls form a cycle through ISRAM: f -> g -> f"),
        "{error}"
    );
    // The call back is dead code in `g`: no cycle.
    let dead = through_shared.replace(
        "20000100:\tcbz\tr0, 20000106 <g+0x6>",
        "20000100:\tb.n\t20000106 <g+0x6>",
    );
    assert!(run(&dead, &[], &[]).is_ok());
}
