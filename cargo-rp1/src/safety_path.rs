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
//!    `bx ip` body. A target that cannot be read, lies in no sized function or is not the start
//!    of one fails, and so does a function that shares bytes with a symbol of another extent.
//! 3. Control flow: no indirect branch (`blx rN`, `bx rN` other than `bx lr`, any other write of
//!    pc). A function returns and tail calls with the lr it was entered with: it leaves lr and
//!    sp alone, or saves lr first in one prologue and undoes that whole frame directly before
//!    each exit. A store through sp stays in the frame, below the saved lr. A branch lands on an
//!    instruction, and nothing runs into data or off the end. `svc`, `bkpt`, `udf` and a write
//!    of MSP, PSP or CONTROL are refused, and so is an instruction or a line of the listing the
//!    check does not know.
//! 4. Branch tables: every entry of a `tbb`/`tbh` table, read from the data after the
//!    instruction, lands on an instruction of the same function. The index is taken to be
//!    within the table, as the compiler laid it out. The alignment byte of an odd `tbb` table
//!    counts as an entry, so such a table is refused.
//! 5. Data: an address the code builds that lies in a section of the image, in core-local memory
//!    or in the image's part of shared SRAM is in the resident code, in a resident static
//!    ([`Data`]) or on the link page. An address is a `mov`
//!    immediate, a literal word of the function, or a `movt` with its `movw` directly on the way
//!    to it. What a load or store reaches at a constant offset from such an address, before
//!    the register is written again, is held to the same. Other arithmetic, index registers,
//!    copies and pointers read from memory are not followed. pc is read only to load a literal
//!    of the function.
//! 6. Table: `rp1::safety::TABLE` and `rp1::safety::OUTPUTS` are one named static each, of one
//!    module, wholly in `.shared`. The table's words that address the image point into the rows,
//!    and at least one does.
//!
//! Rules 3 to 5 ([`body`]) recognise the shapes the compiler gives the gate and refuse others,
//! correct or not. Statics are recognised by name and section: the ELF does not record which
//! were marked `#[rp1_rt::resident]`.
//!
//! `lab/safe-outputs/static_check.py` implements the same rules apart from this module, for the
//! images of this repository. It does not read the vectors of rule 1.
//!
//! Not walked: the application's `Safe::service` path (an owner thread or IRQ), and a terminal
//! operation (`finish`, panic, fault) into which LTO folded `__rp1_safety_end`.
use crate::Result;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;

mod body;
use body::Line;

/// The installed handlers of the monitor and the backstop: one per core, under these names.
pub const SYSTICKS: [&str; 2] = ["__rp1_p0_SysTick", "__rp1_p1_SysTick"];
/// The terminal hook, a root when it is a function of its own (often inlined).
pub const TERMINAL_HOOK: &str = "__rp1_safety_end";
/// The SysTick vector: word 15 of each core's 80-word table.
pub const SYSTICK_VECTOR: usize = 15;

/// The generated table and its rows, by the end of their paths: named statics in `.shared`.
const TABLE: &str = "::rp1::safety::TABLE";
const OUTPUTS: &str = "::rp1::safety::OUTPUTS";
/// The other statics the handlers may address, and their sections: the gate's words, each core's
/// monitor and backstop state, and the statics of `lab/safe-outputs` and `lab/lease`, which their
/// handlers write through rp1-hal's `test-hooks` (no product handler runs application code).
const RESIDENT: [(&str, &str); 7] = [
    ("rp1_hal::safety::io::WORDS", ".shared"),
    ("rp1_hal::safety::io::MONITOR", ".bss"),
    ("rp1_hal::safety::io::BACKSTOP", ".bss"),
    ("safe_outputs::probe::STATS", ".shared"),
    ("safe_outputs::probe::DUE", ".bss"),
    ("safe_outputs::probe::ENTRY", ".bss"),
    ("lease_lab::probe::TICKS", ".bss"),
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
        if let Some(t) = containing.clone().find(|f| thunk(f))
            && let Some(other) = containing.find(|f| *f != t)
        {
            return Err(format!(
                "0x{address:08x}, where thunk {} overlaps {}",
                t.name, other.name
            ));
        }
        if address != first.start {
            let kind = if thunk(first) { "thunk " } else { "" };
            return Err(format!(
                "0x{address:08x}, inside {kind}{} (at 0x{:08x})",
                first.name, first.start
            ));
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
    let mut walk = Walk::default();
    let instructions = instructions(image.disassembly, &mut walk.errors);
    let body = |f: &Function| {
        instructions
            .range(f.start..f.end)
            .map(|(&at, &(op, args))| Line::new(at, op, args))
            .collect::<Vec<_>>()
    };
    let data = Data::new(image, &mut walk.errors);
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
        for other in &functions {
            if other.start < end
                && start < other.end
                && (other.start, other.end) != (start, end)
                && !thunk(&f)
            {
                walk.errors.push(format!(
                    "0x{start:08x}: {} shares bytes with {} (0x{:08x}..0x{:08x})",
                    f.name, other.name, other.start, other.end
                ));
            }
        }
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
            body::check(&data, &f, &code)
                .into_iter()
                .map(|(at, e)| format!("0x{at:08x}: {}: {e}", f.name)),
        );
        for line in code {
            if !line.is_direct() {
                continue;
            }
            let Line { at, op, args, .. } = line;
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
    walk
}

/// The data the handlers may address.
struct Data<'a> {
    image: &'a Image<'a>,
    /// The resident statics ([`RESIDENT`], the table and its rows), each wholly in its section.
    resident: Vec<&'a Function>,
}

impl<'a> Data<'a> {
    /// Finds the resident statics and applies rule 6.
    fn new(image: &'a Image<'a>, errors: &mut Vec<String>) -> Self {
        let mut resident: Vec<&Function> = image
            .statics
            .iter()
            .filter(|s| {
                RESIDENT
                    .iter()
                    .any(|(name, section)| field_of(&s.name) == *name && image.lies_in(s, section))
            })
            .collect();
        let mut found = Vec::new();
        for suffix in [TABLE, OUTPUTS] {
            let name = suffix.trim_start_matches(':');
            let hits: Vec<_> = image
                .statics
                .iter()
                .filter(|s| s.name.ends_with(suffix))
                .collect();
            match hits[..] {
                [hit] if image.lies_in(hit, ".shared") => found.push(hit),
                [hit] => errors.push(format!(
                    "{} at 0x{:08x}..0x{:08x} is not in .shared",
                    hit.name, hit.start, hit.end
                )),
                _ => errors.push(format!("expected one static {name}, found {}", hits.len())),
            }
        }
        if let [table, rows] = found[..] {
            if table.name.strip_suffix(TABLE) != rows.name.strip_suffix(OUTPUTS)
                || table.start < rows.end && rows.start < table.end
            {
                errors.push(format!(
                    "{} and {} are not two statics of one module",
                    table.name, rows.name
                ));
            } else {
                errors.extend(image.table_errors(table, rows));
                resident.extend(found);
            }
        }
        Self { image, resident }
    }

    /// Whether a section of the image has an address with this high half.
    fn has_high_half(&self, high: u32) -> bool {
        self.image.sections.iter().any(|s| {
            u64::from(s.start) < crate::memory::IMAGE.end
                && (s.start >> 16..=(s.end - 1) >> 16).contains(&high)
        })
    }

    /// What an address is in, if that is a part of the image, or memory of the image that no
    /// section has, which the handlers may not address.
    fn foreign(&self, address: u32) -> Option<String> {
        let image = self.image;
        let resident = [&image.resident_isram, &image.resident_text]
            .iter()
            .any(|r| r.contains(&address))
            || self.resident.iter().any(|s| contains(s, address));
        if resident || u64::from(address) >= crate::memory::IMAGE.end {
            return None;
        }
        let section = match containing(&image.sections, address) {
            Some(section) => &section.name,
            None if [
                crate::memory::ISRAM,
                crate::memory::DSRAM,
                crate::memory::IMAGE,
            ]
            .iter()
            .any(|memory| memory.contains(&address.into())) =>
            {
                "no section"
            }
            None => return None,
        };
        let name = containing(&image.statics, address)
            .or_else(|| containing(&image.functions, address))
            .map_or("no sized symbol", |s| &s.name);
        Some(format!("({name}) in {section}, not a resident static"))
    }
}

impl Image<'_> {
    fn lies_in(&self, symbol: &Function, section: &str) -> bool {
        self.sections
            .iter()
            .any(|s| s.name == section && s.start <= symbol.start && symbol.end <= s.end)
    }

    /// The words of the table that do not point into its rows but into the image.
    fn table_errors(&self, table: &Function, rows: &Function) -> Vec<String> {
        let shared = containing(&self.sections, table.start).map_or(0, |s| s.start);
        let mut errors = Vec::new();
        let mut points = false;
        for at in (table.start..table.end).step_by(4) {
            let offset = at - table.start;
            let Ok(word) = crate::word(self.shared, (at - shared) as usize) else {
                errors.push(format!("{} +{offset} has no contents", table.name));
                break;
            };
            if contains(rows, word) {
                points = true;
            } else if let Some(section) = containing(&self.sections, word) {
                errors.push(format!(
                    "{} +{offset} points to 0x{word:08x} in {}, not into {}",
                    table.name, section.name, rows.name
                ));
            }
        }
        if !points {
            errors.push(format!(
                "no word of {} points into {}",
                table.name, rows.name
            ));
        }
        errors
    }
}

fn contains(symbol: &Function, address: u32) -> bool {
    symbol.start <= address && address < symbol.end
}

fn containing(symbols: &[Function], address: u32) -> Option<&Function> {
    symbols.iter().find(|s| contains(s, address))
}

/// The static a symbol belongs to: the optimizer may split one into a symbol per field
/// (`NAME.0`).
fn field_of(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((name, field)) if field.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => name,
    }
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

/// Address → (mnemonic, operands) of every instruction line of `objdump -d`. Two lines at one
/// address are an error.
fn instructions<'a>(text: &'a str, errors: &mut Vec<String>) -> BTreeMap<u32, (&'a str, &'a str)> {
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
        let args = parts.next().unwrap_or("").trim();
        if out.insert(address, (op, args)).is_some() {
            errors.push(format!("0x{address:08x}: two instructions in the listing"));
        }
    }
    out
}

/// The first hexadecimal number of six to eight digits that starts the operands or follows a
/// space or comma: the branch target objdump prints.
fn target(args: &str) -> Option<u32> {
    args.split([' ', ',', '\t'])
        .find(|t| (6..=8).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|t| u32::from_str_radix(t, 16).ok())
}

/// The address a long-branch thunk's three instructions jump to: exactly `movw ip, #lo`,
/// `movt ip, #hi`, `bx ip`, to a Thumb address.
fn thunk_target(body: &[Line<'_>]) -> Option<u32> {
    let [movw, movt, bx] = body else {
        return None;
    };
    let immediate = |line: &Line<'_>, op: &str| {
        let value = line.args.strip_prefix("ip, #")?.parse::<u16>().ok()?;
        (line.op.split('.').next() == Some(op)).then_some(u32::from(value))
    };
    let target = immediate(movt, "movt")? << 16 | immediate(movw, "movw")?;
    // `bx` to an even address faults.
    (bx.op.split('.').next() == Some("bx") && bx.args == "ip" && target & 1 == 1)
        .then_some(target & !1)
}

#[cfg(test)]
mod tests;
