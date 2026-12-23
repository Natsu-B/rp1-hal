//! The resident part of the safety outputs (design §3.9 C-1): in an image whose NOTE declares
//! safety outputs (SAFETY record), the monitor's and the backstop's SysTick handlers, the
//! terminal hook `__rp1_safety_end` when it is a function of its own, and every function they
//! reach by direct branches keep to the resident part. The rules (docs/safety.md §4):
//!
//! 1. Roots: each SysTick vector installs its handler, a sized function with instructions, wholly
//!    in the resident ISRAM.
//! 2. Functions: every function reached lies wholly in the resident part. The walk reads the
//!    address of each direct branch and call (`b`, `bl`, immediate `blx`, `cbz`/`cbnz`,
//!    conditional or not) and follows a linker's long-branch thunk through its `movw`/`movt`/
//!    `bx ip` body. A target that cannot be read or lies in no sized function fails.
//! 3. No indirect branch: `blx rN`, `bx rN` other than `bx lr`, and every other write of pc,
//!    except a return through the stack: a `pop` (or `ldmia sp!`, `ldr pc, [sp], #4`) whose
//!    registers are, with pc for lr, those a `push` (or `stmdb sp!`, `str lr, [sp, #-4]!`) of
//!    the same function saved.
//! 4. Branch tables: every entry of a `tbb`/`tbh` table, read from the data after the
//!    instruction, lands on an instruction of the same function. The index is taken to be
//!    within the table, as the compiler laid it out.
//! 5. Data: an address the code builds (`movw`/`movt`, or a literal word) that lies in a
//!    section of the image is in the resident code, in a resident static ([`resident_static`])
//!    or on the link page.
//! 6. Table: `rp1::safety::TABLE` and `rp1::safety::OUTPUTS` are one named static each in
//!    `.shared`, and the table's words that address the image point into the rows.
//!
//! `lab/safe-outputs/static_check.py` applies the same rules independently to the images of this
//! repository.
//!
//! Not walked: the application's `Safe::service` path (an owner thread or IRQ), and a terminal
//! operation (`finish`, panic, fault) into which LTO folded `__rp1_safety_end`.
use crate::Result;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

/// The installed handlers of the monitor and the backstop: one per core, under these names.
pub const SYSTICKS: [&str; 2] = ["__rp1_p0_SysTick", "__rp1_p1_SysTick"];
/// The terminal hook, a root when it is a function of its own (often inlined).
pub const TERMINAL_HOOK: &str = "__rp1_safety_end";
/// The SysTick vector: word 15 of each core's 80-word table.
pub const SYSTICK_VECTOR: usize = 15;

/// The generated table and its rows, by the end of their paths: named statics in `.shared`.
const TABLE: &str = "::rp1::safety::TABLE";
const OUTPUTS: &str = "::rp1::safety::OUTPUTS";
/// The gate's words and each core's monitor and backstop state.
const GATE_STATICS: [&str; 3] = [
    "rp1_hal::safety::io::WORDS",
    "rp1_hal::safety::io::MONITOR",
    "rp1_hal::safety::io::BACKSTOP",
];
/// The resident statics of `lab/safe-outputs`, which its handlers write through rp1-hal's
/// `test-hooks`. No product handler runs application code.
const LAB_STATICS: [&str; 3] = [
    "safe_outputs::probe::STATS",
    "safe_outputs::probe::DUE",
    "safe_outputs::probe::ENTRY",
];

/// A function: `start..end` and its name. Also a static or a section.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Function {
    pub start: u32,
    pub end: u32,
    pub name: String,
}

/// What the walk needs of an image.
pub struct Image<'a> {
    /// Every sized function symbol in the code sections, any order.
    pub functions: Vec<Function>,
    /// Every sized data symbol, demangled ([`crate::hot_exits::demangle`]).
    pub statics: Vec<Function>,
    /// The allocated sections.
    pub sections: Vec<Function>,
    /// The contents of `.shared`.
    pub shared: &'a [u8],
    /// `objdump -d` text (headings, instructions; raw bytes not shown).
    pub disassembly: &'a str,
    /// The two SysTick vector words (proc0, proc1).
    pub systick_vectors: [u32; 2],
    /// `__rp1_resident_isram..__rp1_resident_isram_end`.
    pub resident_isram: Range<u32>,
    /// `__rp1_resident_text..__rp1_resident_text_end`.
    pub resident_text: Range<u32>,
}

/// The outcome of the walk: the functions reached (by start), and what failed.
#[derive(Debug, Default)]
pub struct Walk {
    pub reached: BTreeMap<u32, Function>,
    /// Reached functions that are not wholly resident, with their path from a root.
    pub outside: Vec<(String, Vec<String>)>,
    /// Every other failure: roots, branches, thunks, data addresses, the table.
    pub errors: Vec<String>,
}

const THUNK_PREFIXES: [&str; 3] = crate::isram::THUNK_PREFIXES;

/// The walk from the roots; see the module documentation.
pub fn walk(image: &Image<'_>) -> Walk {
    let mut functions = image.functions.clone();
    functions.sort();
    functions.dedup();
    let thunk = |f: &Function| THUNK_PREFIXES.iter().any(|p| f.name.starts_with(p));
    // The function a branch to `address` enters: the first containing it, in (start, end, name)
    // order. A linker thunk is entered only at its start, and a thunk that shares bytes with
    // another sized symbol is refused rather than walked under either name.
    let function_at = |address: u32| -> std::result::Result<&Function, String> {
        let mut containing = functions
            .iter()
            .filter(|f| f.start <= address && address < f.end);
        let first = containing
            .clone()
            .next()
            .ok_or_else(|| format!("0x{address:08x}, which is in no sized function"))?;
        if let Some(t) = containing.clone().find(|f| thunk(f)) {
            if let Some(other) = containing.find(|f| *f != t) {
                return Err(format!(
                    "0x{address:08x}, where thunk {} overlaps {}",
                    t.name, other.name
                ));
            }
            if address != t.start {
                return Err(format!(
                    "0x{address:08x}, inside thunk {} (at 0x{:08x})",
                    t.name, t.start
                ));
            }
        }
        Ok(first)
    };
    let named = |name: &str| functions.iter().find(|f| f.name == name);
    let ranges = [image.resident_isram.clone(), image.resident_text.clone()];
    let resident = |f: &Function| {
        ranges
            .iter()
            .any(|r| r.start <= f.start && f.end <= r.end && f.start < f.end)
    };
    let instructions = instructions(image.disassembly);
    let body = |f: &Function| {
        instructions
            .range(f.start..f.end)
            .map(|(&a, &(op, args))| (a, op, args))
            .collect::<Vec<_>>()
    };

    let mut walk = Walk::default();
    let mut roots = Vec::new();
    for (core, name) in SYSTICKS.iter().enumerate() {
        let Some(f) = named(name) else {
            walk.errors.push(format!(
                "{name} is missing: proc{core}'s safety SysTick handler is not a sized function"
            ));
            continue;
        };
        let vector = image.systick_vectors[core] & !1;
        if vector != f.start {
            walk.errors.push(format!(
                "vector {SYSTICK_VECTOR} of proc{core} installs 0x{vector:08x}, not {name} at 0x{:08x}",
                f.start
            ));
        }
        if !(image.resident_isram.start <= f.start && f.end <= image.resident_isram.end) {
            walk.errors.push(format!(
                "{name} at 0x{:08x}..0x{:08x} is not in the resident ISRAM",
                f.start, f.end
            ));
        }
        if body(f).is_empty() {
            walk.errors
                .push(format!("{name} at 0x{:08x} has no instructions", f.start));
        }
        roots.push(f.clone());
    }
    if let Some(f) = named(TERMINAL_HOOK) {
        roots.push(f.clone());
    }

    // Breadth first, so that each function is reported with a shortest path from its root.
    let mut via: BTreeMap<u32, u32> = BTreeMap::new();
    let mut queue = VecDeque::new();
    for root in roots {
        if via.insert(root.start, root.start).is_none() {
            queue.push_back(root);
        }
    }
    let mut enqueue = |from: u32, callee: &Function, queue: &mut VecDeque<Function>| {
        if let std::collections::btree_map::Entry::Vacant(e) = via.entry(callee.start) {
            e.insert(from);
            queue.push_back(callee.clone());
        }
    };
    while let Some(f) = queue.pop_front() {
        let (start, end) = (f.start, f.end);
        walk.reached.insert(start, f.clone());
        let code = body(&f);
        if thunk(&f) {
            match thunk_target(&code) {
                None => walk.errors.push(format!(
                    "{} at 0x{start:08x} is not a movw/movt/bx ip thunk",
                    f.name
                )),
                Some(target) => match function_at(target) {
                    Ok(callee) => enqueue(start, callee, &mut queue),
                    Err(e) => walk
                        .errors
                        .push(format!("0x{start:08x}: {} jumps to {e}", f.name)),
                },
            }
            continue;
        }
        walk.errors.extend(
            computed_branches(&code)
                .into_iter()
                .chain(data_addresses(image, &code))
                .map(|(at, e)| format!("0x{at:08x}: {}: {e}", f.name)),
        );
        for (at, op, args) in code {
            if !direct(op, args) {
                continue;
            }
            let Some(target) = target(args) else {
                walk.errors.push(format!(
                    "0x{at:08x}: branch without a readable target {op} {args}, from {}",
                    f.name
                ));
                continue;
            };
            if (start..end).contains(&target) {
                continue;
            }
            match function_at(target) {
                Ok(callee) => enqueue(start, callee, &mut queue),
                Err(e) => walk
                    .errors
                    .push(format!("0x{at:08x}: {op} to {e}, from {}", f.name)),
            }
        }
    }
    // The paths of the functions outside the resident part.
    let name_of = |a: u32| {
        walk.reached
            .get(&a)
            .map_or(String::new(), |f| f.name.clone())
    };
    let outside: Vec<_> = walk
        .reached
        .values()
        .filter(|f| !resident(f))
        .map(|f| {
            let mut chain = vec![f.start];
            let mut at = f.start;
            while via[&at] != at {
                at = via[&at];
                chain.push(at);
            }
            chain.reverse();
            (f.name.clone(), chain.into_iter().map(name_of).collect())
        })
        .collect();
    walk.outside = outside;
    walk.errors.extend(table_errors(image));
    walk
}

/// One instruction or data directive: its address, mnemonic and operands.
type Line<'a> = (u32, &'a str, &'a str);

/// Rules 3 and 4: the branches of a function to an address the code computes.
fn computed_branches(body: &[Line<'_>]) -> Vec<(u32, String)> {
    let saved: BTreeSet<u16> = body
        .iter()
        .filter_map(|(_, op, args)| saved_lr(op, args))
        .collect();
    let instructions: BTreeSet<u32> = body
        .iter()
        .filter(|(_, op, _)| !op.starts_with('.'))
        .map(|&(at, ..)| at)
        .collect();
    let mut errors = Vec::new();
    for (n, &(at, op, args)) in body.iter().enumerate() {
        if matches!(crate::mnemonic::decode(op).base, "tbb" | "tbh") {
            match table_targets(&body[n..]) {
                None => errors.push((
                    at,
                    format!("branch table of {op} {args} cannot be read after the instruction"),
                )),
                Some(targets) => errors.extend(
                    targets
                        .into_iter()
                        .filter(|target| !instructions.contains(target))
                        .map(|target| {
                            let why = "which is no instruction of the function";
                            (at, format!("branch table of {op} to 0x{target:08x}, {why}"))
                        }),
                ),
            }
        } else if let Some(restored) = stack_return(op, args) {
            if !saved.contains(&restored) {
                errors.push((
                    at,
                    format!("{op} {args} pops pc without a push of lr with these registers"),
                ));
            }
        } else if indirect(op, args) {
            errors.push((at, format!("indirect branch {op} {args}")));
        }
    }
    errors
}

/// Rule 5: the addresses a function builds in a section of the image that is neither resident
/// nor the link page.
fn data_addresses(image: &Image<'_>, body: &[Line<'_>]) -> Vec<(u32, String)> {
    let mut errors = Vec::new();
    for (at, address) in addresses(body) {
        let Some(address) = address else {
            errors.push((at, "movt of an image address without its movw".to_string()));
            continue;
        };
        let resident = [&image.resident_isram, &image.resident_text]
            .iter()
            .any(|r| r.contains(&address));
        if resident || u64::from(address) >= crate::memory::IMAGE.end {
            continue;
        }
        let Some(section) = containing(&image.sections, address) else {
            continue;
        };
        let mut symbols = image.statics.iter().filter(|s| contains(s, address));
        if symbols.clone().any(|s| resident_static(&s.name)) {
            continue;
        }
        let name = symbols
            .next()
            .or_else(|| containing(&image.functions, address))
            .map_or("no sized symbol", |s| &s.name);
        errors.push((
            at,
            format!(
                "addresses 0x{address:08x} ({name}) in {}, not a resident static",
                section.name
            ),
        ));
    }
    errors
}

/// Rule 6: the generated table and its rows.
fn table_errors(image: &Image<'_>) -> Vec<String> {
    let mut errors = Vec::new();
    let mut found = Vec::new();
    for suffix in [TABLE, OUTPUTS] {
        let name = suffix.trim_start_matches(':');
        let hits: Vec<_> = image
            .statics
            .iter()
            .filter(|s| s.name.ends_with(suffix))
            .collect();
        let [hit] = hits[..] else {
            errors.push(format!("expected one static {name}, found {}", hits.len()));
            continue;
        };
        match containing(&image.sections, hit.start) {
            Some(section) if section.name == ".shared" => found.push((hit, section)),
            section => errors.push(format!(
                "{} at 0x{:08x} is in {}, not in .shared",
                hit.name,
                hit.start,
                section.map_or("no section", |s| &s.name)
            )),
        }
    }
    let [(table, shared), (rows, _)] = found[..] else {
        return errors;
    };
    for at in (table.start..table.end).step_by(4) {
        let offset = at - table.start;
        let Ok(word) = crate::word(image.shared, (at - shared.start) as usize) else {
            errors.push(format!("{} +{offset} has no contents", table.name));
            break;
        };
        if let Some(section) = containing(&image.sections, word)
            && !contains(rows, word)
        {
            errors.push(format!(
                "{} +{offset} points to 0x{word:08x} in {}, not into {}",
                table.name, section.name, rows.name
            ));
        }
    }
    errors
}

fn contains(symbol: &Function, address: u32) -> bool {
    symbol.start <= address && address < symbol.end
}

fn containing(symbols: &[Function], address: u32) -> Option<&Function> {
    symbols.iter().find(|s| contains(s, address))
}

/// Whether a static (demangled) is one the handlers may address: the gate's words, each core's
/// monitor and backstop state, the generated table and its rows, or the counters of
/// `lab/safe-outputs`. The optimizer may split a static into one symbol per field (`NAME.0`).
fn resident_static(name: &str) -> bool {
    let name = match name.rsplit_once('.') {
        Some((name, field)) if field.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => name,
    };
    GATE_STATICS.contains(&name)
        || LAB_STATICS.contains(&name)
        || name.ends_with(TABLE)
        || name.ends_with(OUTPUTS)
}

/// The check `cargo rp1 check` applies: `declared` is the NOTE's SAFETY record. Returns how many
/// functions the walk reached (`None` without safety outputs).
pub fn check(declared: bool, image: Option<&Image<'_>>) -> Result<Option<usize>> {
    let names = |image: &Image<'_>| image.functions.iter().any(|f| f.name == TERMINAL_HOOK);
    if !declared {
        if image.is_some_and(names) {
            return Err(format!(
                "the NOTE declares no safety outputs, but the image has {TERMINAL_HOOK}: \
                 the NOTE and the image come from different builds"
            )
            .into());
        }
        return Ok(None);
    }
    let Some(image) = image else {
        return Err(
            "the NOTE declares safety outputs, but the image has no resident part \
                    (__rp1_resident_text): their resident path cannot be checked"
                .into(),
        );
    };
    let walk = walk(image);
    if walk.errors.is_empty() && walk.outside.is_empty() {
        return Ok(Some(walk.reached.len()));
    }
    let mut lines: Vec<String> = walk.errors.iter().map(|e| format!("  {e}")).collect();
    for (_, chain) in &walk.outside {
        lines.push(format!("  not resident: {}", chain.join(" -> ")));
    }
    Err(format!(
        "the safety outputs' resident path fails (the two SysTick handlers, {TERMINAL_HOOK} and \
         what they reach by direct branches; docs/safety.md section 4):\n{}\n\
         Images with safety outputs are supported at the release profile's opt-level (\"s\") only; \
         at \"z\" the gate's helpers were observed outlined out of the resident part",
        lines.join("\n")
    )
    .into())
}

/// Address → (mnemonic, operands) of every instruction line of `objdump -d`.
fn instructions(text: &str) -> BTreeMap<u32, (&str, &str)> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.ends_with(">:") {
            continue;
        }
        let Some((address, rest)) = line.split_once(':') else {
            continue;
        };
        let Ok(address) = u32::from_str_radix(address.trim(), 16) else {
            continue;
        };
        let rest = rest.split('@').next().unwrap_or("").trim();
        let mut parts = rest.splitn(2, char::is_whitespace);
        let op = parts.next().unwrap_or("");
        if op.is_empty() {
            continue;
        }
        out.insert(address, (op, parts.next().unwrap_or("").trim()));
    }
    out
}

fn is_register(operand: &str) -> bool {
    let name = operand
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    matches!(name, "sb" | "sl" | "fp" | "ip" | "lr" | "sp" | "pc")
        || name
            .strip_prefix('r')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A branch or call to an address, with or without a condition: `b`, `bl`, `blx <address>`,
/// `cbz`, `cbnz`.
fn direct(op: &str, args: &str) -> bool {
    let m = crate::mnemonic::decode(op);
    match m.base {
        "cbz" | "cbnz" => true,
        "b" | "bl" | "blx" => !is_register(args),
        _ => false,
    }
}

/// The first hexadecimal number of six to eight digits that starts the operands or follows a
/// space or comma: the branch target objdump prints.
fn target(args: &str) -> Option<u32> {
    args.split([' ', ',', '\t'])
        .find(|t| (6..=8).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|t| u32::from_str_radix(t, 16).ok())
}

/// The registers of a `{...}` list as a bit mask.
fn register_mask(args: &str) -> u16 {
    let list = args.split('{').nth(1).and_then(|l| l.split('}').next());
    let mut mask = 0;
    for part in list.into_iter().flat_map(|l| l.split(',')) {
        let mut ends = part.split('-').map(crate::reg);
        if let Some(Some(first)) = ends.next() {
            let last = ends.next().flatten().unwrap_or(first);
            mask |= (first..=last).fold(0, |m, r| m | 1 << r);
        }
    }
    mask
}

const LR: u16 = 1 << 14;
const PC: u16 = 1 << 15;

/// The registers a push of lr onto the stack saves.
fn saved_lr(op: &str, args: &str) -> Option<u16> {
    match crate::mnemonic::decode(op).base {
        "push" => Some(register_mask(args)),
        "stmdb" if args.starts_with("sp!") => Some(register_mask(args)),
        "str" if args == "lr, [sp, #-4]!" => Some(LR),
        _ => None,
    }
    .filter(|mask| mask & LR != 0)
}

/// The registers a return through the stack restores, with lr for pc.
fn stack_return(op: &str, args: &str) -> Option<u16> {
    match crate::mnemonic::decode(op).base {
        "pop" => Some(register_mask(args)),
        "ldm" | "ldmia" if args.starts_with("sp!") => Some(register_mask(args)),
        "ldr" if args == "pc, [sp], #4" => Some(PC),
        _ => None,
    }
    .filter(|mask| mask & PC != 0)
    .map(|mask| mask & !PC | LR)
}

/// A branch through a register or another write of pc (table branches and returns through the
/// stack aside).
fn indirect(op: &str, args: &str) -> bool {
    let first = args.split(',').next().and_then(crate::reg);
    match crate::mnemonic::decode(op).base {
        "bx" => first != Some(14),
        "blx" => first.is_some(),
        "ldm" | "ldmia" | "ldmdb" | "ldmfd" | "ldmea" => register_mask(args) & PC != 0,
        "cmp" | "cmn" | "tst" | "teq" | "str" | "strd" => false,
        _ => first == Some(15),
    }
}

/// The targets of the table branch at the start of `body`, from the data directives after it.
/// An odd number of `tbb` entries is followed by one alignment byte, 0.
fn table_targets(body: &[Line<'_>]) -> Option<Vec<u32>> {
    let (&(at, op, args), rest) = body.split_first()?;
    if !args.starts_with("[pc,") {
        return None;
    }
    let mut data = Vec::new();
    for &(address, directive, values) in rest {
        let size = match directive {
            ".word" => 4,
            ".short" => 2,
            ".byte" => 1,
            _ if !directive.starts_with('.') => break,
            _ => return None,
        };
        if address != at + 4 + data.len() as u32 {
            return None;
        }
        for value in values.split(',') {
            let value = u32::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()?;
            data.extend_from_slice(&value.to_le_bytes()[..size]);
        }
    }
    let byte = crate::mnemonic::decode(op).base == "tbb";
    if byte && data.len() > 1 && data.last() == Some(&0) {
        data.pop();
    }
    let width = if byte { 1 } else { 2 };
    if data.is_empty() || data.len() % width != 0 {
        return None;
    }
    let entry = |e: &[u8]| e.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
    Some(data.chunks(width).map(|e| at + 4 + 2 * entry(e)).collect())
}

/// The addresses a function builds, each with the instruction that completes it: `movw` (or
/// `mov`) then `movt` on one register, and literal words. A conditional low half does not
/// replace the one before it. `None`: a `movt` of the image's memory with no low half before it.
fn addresses(body: &[Line<'_>]) -> Vec<(u32, Option<u32>)> {
    let mut low: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
    let mut out = Vec::new();
    for &(at, op, args) in body {
        if op == ".word" {
            out.extend(args.split(',').map(|v| (at, crate::immediate(v))));
            continue;
        }
        let m = crate::mnemonic::decode(op);
        let mut parts = args.split(',').map(str::trim);
        let (Some(register), Some(value)) = (
            parts.next().and_then(crate::reg),
            parts
                .next()
                .filter(|v| v.starts_with('#'))
                .and_then(crate::immediate),
        ) else {
            continue;
        };
        match m.base {
            "mov" | "movs" | "movw" => {
                let halves = low.entry(register).or_default();
                if !m.is_conditional() {
                    halves.clear();
                }
                halves.push(value & 0xffff);
            }
            "movt" => match low.get(&register) {
                Some(halves) => out.extend(halves.iter().map(|l| (at, Some(value << 16 | l)))),
                None if matches!(value, 0x1000 | 0x2000) => out.push((at, None)),
                None => {}
            },
            _ => {}
        }
    }
    out
}

/// The address a long-branch thunk's three instructions jump to: exactly `movw ip, #lo`,
/// `movt ip, #hi`, `bx ip`.
fn thunk_target(body: &[(u32, &str, &str)]) -> Option<u32> {
    let [(_, movw, low), (_, movt, high), (_, bx, reg)] = body else {
        return None;
    };
    let base = |op: &str| op.split('.').next().unwrap_or(op).to_string();
    if base(movw) != "movw" || base(movt) != "movt" || base(bx) != "bx" || reg.trim() != "ip" {
        return None;
    }
    let immediate = |args: &str| {
        let value = args.strip_prefix("ip,")?.trim().strip_prefix('#')?;
        let value = value.split_whitespace().next()?;
        let value: i64 = value.parse().ok()?;
        Some((value as u32) & 0xffff)
    };
    Some((immediate(high)? << 16 | immediate(low)?) & !1)
}

#[cfg(test)]
mod tests;
