//! Automatic ISRAM placement (design.md §3.3, v0.2): a call-graph plan for the second link.
//!
//! Roots are the functions already in `.isram` (manual `#[isram]`) and the exception handlers
//! of both vector tables. Everything statically reachable from a root by a direct branch is
//! planned into the common ISRAM image, except:
//! - boundaries: `#[cold]` functions (`.text.cold`) and the panic / formatting machinery of
//!   `core` ([`is_panic_or_fmt`]). They stay in shared SRAM and the search does not continue
//!   through them;
//! - pre-ISRAM code: everything the reset path runs before the per-core ISRAM copy exists
//!   (`__rp1_reset*`, `__rp1_initialize` and their callees up to the core entry points);
//! - merged functions: a symbol that shares its address with another one (LLVM merges
//!   identical functions, e.g. a `loop { wfe }` entry with `__rp1_default`). Only one of the
//!   names has a `.text.<symbol>` input section and the ELF does not say which.
//!
//! Indirect calls (function pointers, `dyn`) are not visible in the ELF and stay where they
//! are; that only costs speed, never correctness, because both cores carry the same ISRAM
//! image and shared SRAM code stays callable from anywhere.
use crate::Result;
use object::{Object, ObjectSection, ObjectSymbol, SymbolKind};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};

pub const ISRAM_START: u64 = 0x1000_0000;
pub const ISRAM_SIZE: u64 = 8192;
/// Estimated size of one long-branch thunk lld adds per ISRAM → shared SRAM callee.
const THUNK_BYTES: u64 = 10;
const THUNK_PREFIXES: [&str; 3] = [
    "__Thumbv7ABSLongThunk_",
    "__ThumbV7PILongThunk_",
    "__ThumbV7ABSLongThunk_",
];
/// Startup symbols that run before ISRAM is populated, and where that path ends.
const PRE_ISRAM_ROOTS: [&str; 3] = ["__rp1_reset0", "__rp1_reset1", "__rp1_initialize"];
const PRE_ISRAM_STOP: [&str; 2] = ["__rp1_proc0_main", "__rp1_proc1_main"];

#[derive(Clone, Debug)]
pub struct Function {
    pub address: u64,
    pub size: u64,
    pub section: String,
    /// Another function symbol has the same address.
    pub merged: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Functions to move, in a stable order, with their sizes.
    pub functions: Vec<(String, u64)>,
    /// Bytes already in `.isram` (manual placement and thunks).
    pub current_bytes: u64,
    /// Predicted bytes added by the plan (functions, alignment, thunk estimate).
    pub planned_bytes: u64,
    /// Reachable `#[cold]` functions, left in shared SRAM.
    pub cold: BTreeSet<String>,
    /// Reachable panic and formatting functions ([`is_panic_or_fmt`]), left in shared SRAM.
    pub panic_fmt: BTreeSet<String>,
    /// Reachable functions left in shared SRAM because the reset path needs them first.
    pub pre_isram: BTreeSet<String>,
    /// Reachable functions left in shared SRAM because they are merged with another symbol.
    pub merged: BTreeSet<String>,
}

impl Plan {
    /// The linker fragment included inside `.isram` (`rp1-isram-auto.x`).
    pub fn fragment(&self) -> String {
        let mut s = String::from("/* cargo rp1 build: automatic ISRAM plan */\n");
        for (name, _) in &self.functions {
            s.push_str(&format!("    *(.text.{name})\n"));
        }
        s
    }
    pub fn total_bytes(&self) -> u64 {
        self.current_bytes + self.planned_bytes
    }
}

/// Panic and formatting code (large, cold, and pulling in `core::fmt`), by the demangled path
/// of the symbol: `core::panicking`, the panic entry points elsewhere in `core`
/// (`core::option::unwrap_failed`, `core::slice::index::slice_index_fail`,
/// `core::cell::panic_already_borrowed`, ...), `core::fmt` with the implementations of its
/// traits, and the panic handler. An image's own functions are never matched by their name, so a
/// handler called `on_commutation_failed` is planned like any other.
pub fn is_panic_or_fmt(symbol: &str) -> bool {
    let Ok(demangled) = rustc_demangle::try_demangle(symbol) else {
        return symbol == "rust_begin_unwind";
    };
    // The alternate form leaves out the crate hashes.
    let path = format!("{demangled:#}");
    let core_function = path
        .strip_prefix("core::")
        .and_then(|p| p.rsplit("::").next())
        .is_some_and(|name| {
            name.starts_with("panic") || name.ends_with("_fail") || name.ends_with("_failed")
        });
    path.starts_with("core::panicking::")
        || core_function
        || path.starts_with("core::fmt::")
        || path.starts_with("<core::fmt::")
        || path.contains(" as core::fmt::")
        || matches!(
            path.as_str(),
            "rust_begin_unwind" | "__rustc::rust_begin_unwind"
        )
}

fn strip_thunk(name: &str) -> &str {
    THUNK_PREFIXES
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .unwrap_or(name)
}

/// Direct-branch call graph from `objdump -d` text: caller → callees (thunks resolved).
pub fn call_graph(text: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end();
        if let Some(head) = line.strip_suffix(">:") {
            current = head
                .split_once(" <")
                .map(|(_, n)| strip_thunk(n).to_string());
            if let Some(c) = &current {
                graph.entry(c.clone()).or_default();
            }
            continue;
        }
        let Some(caller) = &current else { continue };
        let Some((_, rest)) = line.trim_start().split_once(':') else {
            continue;
        };
        let mut parts = rest.trim().splitn(2, char::is_whitespace);
        let op = parts.next().unwrap_or("");
        let args = parts.next().unwrap_or("");
        if !crate::mnemonic::decode(op).is_direct_branch() {
            continue;
        }
        let Some(start) = args.find('<') else {
            continue;
        };
        let Some(end) = args[start..].find('>') else {
            continue;
        };
        let target = &args[start + 1..start + end];
        let target = target.split('+').next().unwrap_or(target);
        let target = strip_thunk(target);
        if target != caller.as_str() && !target.starts_with(".L") {
            graph.get_mut(caller).unwrap().insert(target.to_string());
        }
    }
    graph
}

/// Plan from the parts (host-testable): symbols, call graph, vector handler names.
pub fn plan_from(
    functions: &BTreeMap<String, Function>,
    graph: &BTreeMap<String, BTreeSet<String>>,
    handlers: &BTreeSet<String>,
    current_bytes: u64,
) -> Plan {
    let empty = BTreeSet::new();
    let callees = |n: &str| graph.get(n).unwrap_or(&empty);
    // Pre-ISRAM closure of the reset path.
    let mut pre = BTreeSet::new();
    let mut queue: VecDeque<String> = PRE_ISRAM_ROOTS.iter().map(|s| s.to_string()).collect();
    while let Some(n) = queue.pop_front() {
        if PRE_ISRAM_STOP.contains(&n.as_str()) || !pre.insert(n.clone()) {
            continue;
        }
        queue.extend(callees(&n).iter().cloned());
    }
    let mut plan = Plan {
        current_bytes,
        ..Plan::default()
    };
    let mut seen = BTreeSet::new();
    let mut queue: VecDeque<String> = functions
        .iter()
        .filter(|(_, f)| f.section == ".isram")
        .map(|(n, _)| n.clone())
        .chain(handlers.iter().cloned())
        .collect();
    let mut planned = BTreeSet::new();
    let mut outgoing = BTreeSet::new();
    while let Some(n) = queue.pop_front() {
        if !seen.insert(n.clone()) {
            continue;
        }
        let Some(f) = functions.get(&n) else { continue };
        let in_isram = f.section == ".isram";
        if !in_isram {
            if f.section == ".text.cold" {
                plan.cold.insert(n);
                continue;
            }
            if is_panic_or_fmt(&n) {
                plan.panic_fmt.insert(n);
                continue;
            }
            if pre.contains(&n) {
                plan.pre_isram.insert(n);
                continue;
            }
            if f.merged {
                plan.merged.insert(n);
                continue;
            }
            if f.section != ".text" {
                continue;
            }
            planned.insert(n.clone());
        }
        queue.extend(callees(&n).iter().cloned());
    }
    // Edges that will still leave ISRAM after the move need a thunk each.
    for n in functions
        .iter()
        .filter(|(n, f)| f.section == ".isram" || planned.contains(*n))
        .map(|(n, _)| n)
    {
        for c in callees(n) {
            if functions.contains_key(c) && !planned.contains(c) {
                let in_isram = functions.get(c).is_some_and(|f| f.section == ".isram");
                if !in_isram {
                    outgoing.insert(c.clone());
                }
            }
        }
    }
    for n in planned {
        let size = functions[&n].size;
        plan.planned_bytes += size.next_multiple_of(4);
        plan.functions.push((n, size));
    }
    plan.planned_bytes += outgoing.len() as u64 * THUNK_BYTES;
    plan
}

/// Plan for a linked RP1 ELF.
pub fn plan(path: &Path, objdump: &Path) -> Result<Plan> {
    let bytes = std::fs::read(path)?;
    let file = object::File::parse(&*bytes)?;
    let mut functions = BTreeMap::new();
    for s in file.symbols() {
        if s.kind() != SymbolKind::Text || s.size() == 0 {
            continue;
        }
        let Some(index) = s.section_index() else {
            continue;
        };
        let section = file.section_by_index(index)?.name()?.to_string();
        functions.insert(
            s.name()?.to_string(),
            Function {
                address: s.address() & !1,
                size: s.size(),
                section,
                merged: false,
            },
        );
    }
    let mut names_at = BTreeMap::<u64, usize>::new();
    for f in functions.values() {
        *names_at.entry(f.address).or_default() += 1;
    }
    for f in functions.values_mut() {
        f.merged = names_at[&f.address] > 1;
    }
    let isram = file.section_by_name(".isram").ok_or("missing .isram")?;
    let vectors = file.section_by_name(".vectors").ok_or("missing .vectors")?;
    let data = vectors.data()?;
    let by_address: BTreeMap<u64, &str> = functions
        .iter()
        .map(|(n, f)| (f.address, n.as_str()))
        .collect();
    let mut handlers = BTreeSet::new();
    // Two 80-word tables, 512-byte aligned: skip the initial SP and the reset entry.
    for table in [0usize, 512] {
        for i in 2..80 {
            let Some(w) = data.get(table + i * 4..table + i * 4 + 4) else {
                break;
            };
            let a = u64::from(u32::from_le_bytes(w.try_into().unwrap()) & !1);
            if let Some(n) = by_address.get(&a) {
                handlers.insert(n.to_string());
            }
        }
    }
    // Padding after a function is not one of its calls.
    let text = crate::function_lines(
        &crate::disassemble(&bytes, objdump)?,
        &crate::code_functions(&file)?,
    );
    let graph = call_graph(&text);
    Ok(plan_from(&functions, &graph, &handlers, isram.size()))
}

/// After the second link: every planned function must now be in ISRAM.
pub fn verify(bytes: &[u8], plan: &Plan) -> Result<()> {
    let file = object::File::parse(bytes)?;
    let placed: BTreeMap<String, u64> = file
        .symbols()
        .filter(|s| s.kind() == SymbolKind::Text)
        .filter_map(|s| Some((s.name().ok()?.to_string(), s.address() & !1)))
        .collect();
    let missing: Vec<_> = plan
        .functions
        .iter()
        .filter(|(n, _)| {
            !placed
                .get(n)
                .is_some_and(|a| (ISRAM_START..ISRAM_START + ISRAM_SIZE).contains(a))
        })
        .map(|(n, _)| n.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "planned functions not placed in ISRAM (no .text.<symbol> input section?): {}",
            missing.join(", ")
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANIC: &str = "_RNvNtCshyNPUZkqTc0_4core9panicking5panic";
    const DUMP: &str = "
10000000 <hot>:
10000000:\tpush\t{r7, lr}
10000002:\tbl\t10000010 <__Thumbv7ABSLongThunk_helper>
10000006:\tbne.w\t10000000 <hot+0x6>
1000000a:\tbl\t10000020 <__Thumbv7ABSLongThunk_slow_cold>
1000000e:\tb.w\t10000030 <__Thumbv7ABSLongThunk__RNvNtCshyNPUZkqTc0_4core9panicking5panic>

20000400 <__rp1_reset0>:
20000400:\tb.w\t20000500 <__rp1_initialize>

20000500 <__rp1_initialize>:
20000500:\tbl\t20000600 <memcpy>
20000504:\tbl\t20000700 <__rp1_proc0_main>

20000600 <memcpy>:
20000600:\tbx\tlr

20000700 <__rp1_proc0_main>:
20000700:\tbl\t20000800 <helper>
20000704:\tbl\t20000900 <memset>

20000800 <helper>:
20000800:\tbl\t20000600 <memcpy>
20000804:\tcbz\tr0, 20000a00 <leaf>
20000806:\tbic\tr0, r0, #1
20000808:\tbx\tlr

20000a00 <leaf>:
20000a00:\tbx\tlr
";

    fn f(address: u64, size: u64, section: &str) -> Function {
        Function {
            address,
            size,
            section: section.into(),
            merged: false,
        }
    }

    #[test]
    fn plan_follows_direct_calls_and_stops_at_boundaries() {
        let graph = call_graph(DUMP);
        assert_eq!(
            graph["hot"],
            [PANIC, "helper", "slow_cold"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        let functions: BTreeMap<String, Function> = [
            ("hot", f(0x1000_0000, 0x12, ".isram")),
            ("helper", f(0x2000_0800, 0xa, ".text")),
            ("leaf", f(0x2000_0a00, 2, ".text")),
            ("memcpy", f(0x2000_0600, 2, ".text")),
            ("memset", f(0x2000_0900, 2, ".text")),
            ("slow_cold", f(0x2000_0b00, 0x40, ".text.cold")),
            (PANIC, f(0x2000_0c00, 0x40, ".text")),
            ("__rp1_reset0", f(0x2000_0400, 4, ".boot")),
            ("__rp1_initialize", f(0x2000_0500, 8, ".text")),
            ("__rp1_proc0_main", f(0x2000_0700, 8, ".text")),
        ]
        .into_iter()
        .map(|(n, f)| (n.to_string(), f))
        .collect();
        let plan = plan_from(&functions, &graph, &BTreeSet::new(), 0x14);
        let names: Vec<_> = plan.functions.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["helper", "leaf"]);
        assert_eq!(plan.cold, BTreeSet::from(["slow_cold".to_string()]));
        assert_eq!(plan.panic_fmt, BTreeSet::from([PANIC.to_string()]));
        // memcpy runs before ISRAM is populated, so it stays in shared SRAM.
        assert_eq!(
            plan.pre_isram.iter().collect::<Vec<_>>(),
            [&"memcpy".to_string()]
        );
        // helper (12) + leaf (4) + thunks to memcpy, slow_cold, panic.
        assert_eq!(plan.planned_bytes, 12 + 4 + 3 * THUNK_BYTES);
        assert_eq!(
            plan.fragment().lines().skip(1).collect::<Vec<_>>(),
            ["    *(.text.helper)", "    *(.text.leaf)"]
        );
    }

    /// Symbols as the pinned toolchain mangles them (v0), and the legacy form.
    #[test]
    fn panic_and_fmt_are_matched_by_path() {
        for symbol in [
            PANIC,
            "_ZN4core9panicking5panic17h0123456789abcdefE",
            "_RNvNtCshyNPUZkqTc0_4core6result13unwrap_failed",
            "_RNvNtCshyNPUZkqTc0_4core6option13unwrap_failed",
            "_RNvNtNtCshyNPUZkqTc0_4core5slice5index16slice_index_fail",
            "_RNvNtNtCshyNPUZkqTc0_4core9panicking11panic_const23panic_const_div_by_zero",
            "_RNvNtCshyNPUZkqTc0_4core3fmt5write",
            "_RNvMsa_NtCshyNPUZkqTc0_4core3fmtNtB5_9Formatter3pad",
            // An image's implementation of a `core::fmt` trait.
            "_RNvXNvMs_NtCsl0fzMJuXOLJ_7rp1_hal7loggingNtB7_6Logger5writeNtB2_4SinkNtNtCshyNPUZkqTc0_4core3fmt5Write9write_str",
            "_RNvCs5fGHjzWXRav_7___rustc17rust_begin_unwind",
            "rust_begin_unwind",
        ] {
            assert!(is_panic_or_fmt(symbol), "{symbol}");
        }
        for symbol in [
            // rp1_hal::spi::irq_wait::<..>::cancel_failed_flush
            "_RNvMs3_NtNtCsl0fzMJuXOLJ_7rp1_hal3spi8irq_waitINtB5_8BlockingKh0_TINtNtB9_4gpio3PinKhb_EIB13_Kha_EIB13_Kh9_EEKBY_E19cancel_failed_flushCshwJxiXqP9Ob_11peripherals",
            "_ZN5motor21overcurrent_fail_stop17h0123456789abcdefE",
            "_ZN5motor14drive_failsafe17h0123456789abcdefE",
            "_ZN5motor11panic_brake17h0123456789abcdefE",
            "__aeabi_memcpy",
            "helper",
        ] {
            assert!(!is_panic_or_fmt(symbol), "{symbol}");
        }
    }

    /// A handler merged with another symbol is not planned: its input section may be named
    /// after the other one, so the second link would leave it where it is.
    #[test]
    fn merged_functions_stay() {
        let dump = "
20000100 <__rp1_default>:
20000100:\tbl\t20000200 <leaf>
";
        let merged = Function {
            merged: true,
            ..f(0x2000_0100, 8, ".text")
        };
        let functions: BTreeMap<String, Function> = [
            ("__rp1_default", merged.clone()),
            ("__rp1_proc1_main", merged),
            ("leaf", f(0x2000_0200, 2, ".text")),
        ]
        .into_iter()
        .map(|(n, f)| (n.to_string(), f))
        .collect();
        let handlers = BTreeSet::from(["__rp1_proc1_main".to_string()]);
        let plan = plan_from(&functions, &call_graph(dump), &handlers, 0);
        assert!(plan.functions.is_empty());
        assert_eq!(
            plan.merged.iter().collect::<Vec<_>>(),
            [&"__rp1_proc1_main".to_string()]
        );
    }
}
