//! The resident path of the safety outputs (design §3.9 C-1): in an image whose NOTE declares
//! safety outputs (SAFETY_OUTPUTS record), the monitor's and the backstop's SysTick handlers, the
//! terminal hook `__rp1_safety_end` when it is a function of its own, and every function they
//! reach by direct branches lie in the resident part.
//!
//! The walk is the one of `lab/safe-outputs/static_check.py`: it starts at the handlers the two
//! SysTick vectors install, reads the address of each direct branch and call (`b`, `bl`,
//! immediate `blx`, `cbz`/`cbnz`, conditional or not), follows a linker's long-branch thunk
//! through its `movw`/`movt`/`bx ip` body, and checks the whole extent of each function it
//! reaches. A direct branch whose target cannot be read or lies in no sized function fails.
//! Indirect branches, branch tables and data addresses are not followed here; the lab check
//! covers them for its images.
//!
//! Not walked: the application's `Safe::service` path (an owner thread or IRQ), and a terminal
//! operation (`finish`, panic, fault) into which LTO folded `__rp1_safety_end`.
use crate::Result;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;

/// The installed handlers of the monitor and the backstop: one per core, under these names.
pub const SYSTICKS: [&str; 2] = ["__rp1_p0_SysTick", "__rp1_p1_SysTick"];
/// The terminal hook, a root when it is a function of its own (often inlined).
pub const TERMINAL_HOOK: &str = "__rp1_safety_end";
/// The SysTick vector: word 15 of each core's 80-word table.
pub const SYSTICK_VECTOR: usize = 15;

/// A sized function symbol: `start..end` and its name.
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
    /// Every other failure: roots, branches, thunks.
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
        for (at, op, args) in code {
            if !direct(op, args) {
                continue;
            }
            let Some(target) = target(args) else {
                walk.errors.push(format!(
                    "0x{at:08x}: branch without a readable target {op} {args}"
                ));
                continue;
            };
            if (start..end).contains(&target) {
                continue;
            }
            match function_at(target) {
                Ok(callee) => enqueue(start, callee, &mut queue),
                Err(e) => walk.errors.push(format!("0x{at:08x}: {op} to {e}")),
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
    walk
}

/// The check `cargo rp1 check` applies: `declared` is the NOTE's SAFETY_OUTPUTS record. Returns how many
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
        "the safety outputs' resident path fails (from the two SysTick handlers and {TERMINAL_HOOK}, \
         by direct branches and calls):\n{}\n\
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
