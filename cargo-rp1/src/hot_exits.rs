//! Hot exits: calls that leave ISRAM on every completed iteration of a loop in an ISRAM
//! function, or on every entry of an interrupt handler in ISRAM, assuming a loop with an exit
//! takes it.
//!
//! The automatic ISRAM plan ([`crate::isram`]) leaves `#[cold]`, `#[resident]`, panic and
//! formatting code and pre-ISRAM code in shared SRAM. A direct call from an ISRAM loop to such a
//! function is cheap only when the loop rarely takes it; when the call runs on every iteration,
//! the loop fetches from shared SRAM every time. That is the pattern of two regressions this
//! check finds again: a terminal relay and a baseline probe marked `#[cold]` but called on
//! every iteration of their service loops.
//!
//! Each function in `.isram` gets a control-flow graph of its own instructions, with its
//! dominators and natural loops. A call site is hot when it is unconditional and
//! - it dominates every back-edge source (latch) of a natural loop of its function that
//!   contains it: every completed iteration runs it (a last iteration that leaves the loop
//!   before its latch may not); or
//! - its function is a vector handler and every entry runs it, assuming a loop with an exit
//!   takes it: no end of the handler (a return or tail call, a trap, a call that may not
//!   return) and no loop from which no end can be reached is reachable from the entry without
//!   passing the call. A loop that can exit, such as a retry loop, is taken to exit; a status
//!   poll that never sees its bit would skip the call at run time, so this is a requirement of
//!   the code under that assumption, not a guarantee.
//!
//! A call or tail call to another ISRAM function brings along that function's calls that run
//! every time, through any depth: from a loop, the calls that dominate every return of the
//! callee (a completed iteration returned from it); from a handler, the calls that every
//! invocation runs in the handler's sense. An ISRAM callee may not return when it can reach a
//! trap, a call that may not return or a loop from which no return can be reached; a call to
//! it is then an end of the caller. A call outside ISRAM may not return only when the
//! analysis below proves that it cannot. A hot call leaves ISRAM when its target, after a
//! long-branch thunk, is outside ISRAM. An indirect call (`blx rN`, `bx rN`) is counted
//! separately: its target is not known. Like the other instruction checks, the analysis takes
//! `bx rN` for a jump out of the function (a tail call), as compilers emit it, and a function
//! as entered at its first instruction only. Loops formed by tail calls between ISRAM functions
//! are refused, not analysed, and so is recursion through calls that run every time, which a
//! summary per function cannot express.
//!
//! A call to a function that cannot return ends its path. Which functions cannot return is the
//! least fixed point over every function of the image: a function may return when one of its
//! returns or tail calls is reachable through calls that may return, or when the analysis
//! cannot decode it. Panics end in such functions without a trap after the call, and their
//! fall-through would otherwise add paths that do not exist. A conditional `udf` falls through.
//!
//! A `TBB`/`TBH` table is read with the index bound the register analysis proves. Without one,
//! its extent is the assembler's data mapping symbol (`$d`) after the instruction up to the
//! next mapping symbol, and every entry must target an instruction of the function. The last
//! byte of a TBB table may be an entry or the alignment byte after an odd number of entries;
//! when it targets an instruction, an ISRAM function is analysed both ways and refused unless
//! the result is the same.
//!
//! This is the remaining limit of the table rule: a `$d` extent records where data starts and
//! ends, not how many entries the table has. Padding inside the extent (more than one byte
//! after `.balign`, or the byte in a shared-SRAM function, which is not compared both ways)
//! that happens to decode as an entry adds a path that does not exist, and an added path can
//! hide a hot exit. The check is a lint against accidental calls to shared SRAM on hot paths,
//! not a proof against adversarial layouts.
//!
//! The analysis refuses rather than guesses: an ISRAM function whose control flow it cannot
//! decode (a table it cannot read, another write to the PC, irreducible control flow, a branch
//! into the middle of an instruction, code running into data, a call or vector into ISRAM that
//! is not the start of a sized function, from ISRAM or from shared-SRAM code, a tail-call
//! cycle, recursion through calls that run every time) is an error that names it. A call
//! behind a condition that is always true at run time, and a loop that is itself in shared
//! SRAM, are outside what it sees.
use crate::{Flow, Program, Result, Step, flow_analysis, reg};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

/// A function symbol: its name and its address range.
#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub range: Range<u32>,
}

/// Where a hot call runs every time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Context {
    /// Every completed iteration of the loop with this head address.
    Loop(u32),
    /// Every entry of the handler.
    Handler,
}

/// One call that leaves ISRAM from a hot position.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HotExit {
    /// The ISRAM function with the loop, or the handler.
    pub function: String,
    /// The ISRAM function, called from a hot position of `function`, that makes the call on
    /// every invocation; `None` when `function` makes it itself.
    pub via: Option<String>,
    /// The address of the call.
    pub site: u32,
    /// The callee (symbol, or address when no function starts there); `None` for an indirect
    /// call.
    pub callee: Option<String>,
    pub context: Context,
}

impl HotExit {
    /// `function -> callee (...)`, demangled, as `cargo rp1 check` prints it.
    pub fn line(&self) -> String {
        let callee = self
            .callee
            .as_deref()
            .map_or_else(|| "(indirect)".to_string(), demangle);
        let via = self
            .via
            .as_deref()
            .map(|via| format!(" in {}", demangle(via)))
            .unwrap_or_default();
        let context = match self.context {
            Context::Loop(head) => {
                format!("every completed iteration of the loop at 0x{head:08x}")
            }
            Context::Handler => {
                "every entry of the handler, if a loop with an exit takes it".to_string()
            }
        };
        format!(
            "{} -> {callee} (call at 0x{:08x}{via}; {context})",
            demangle(&self.function),
            self.site
        )
    }
}

/// The symbol without its crate hashes, or as it is when it is not a Rust symbol.
pub fn demangle(symbol: &str) -> String {
    match rustc_demangle::try_demangle(symbol) {
        Ok(demangled) => format!("{demangled:#}"),
        Err(_) => symbol.to_string(),
    }
}

/// The hot calls of an image, each (function, via, site) once.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HotExits {
    /// Direct calls, tail calls and calls through a long-branch thunk to code outside ISRAM.
    pub direct: Vec<HotExit>,
    /// Indirect calls and tail calls, whose callee is not known.
    pub indirect: Vec<HotExit>,
}

/// The mapping symbols of the image: at each address, whether data (`$d`) or code (`$t`, `$a`)
/// follows.
pub(crate) type Mapping = BTreeMap<u32, bool>;

/// Where a call or tail call goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Address(u32),
    Indirect,
}

/// One instruction, by what it does to control flow. Indices are into the function's own
/// instructions.
#[derive(Clone)]
enum Insn {
    Next,
    Call {
        target: Target,
        conditional: bool,
    },
    /// A branch inside the function; `falls` also continues at the next instruction.
    Jump {
        to: Vec<usize>,
        falls: bool,
    },
    Tail {
        target: Target,
        falls: bool,
    },
    Return {
        falls: bool,
    },
    /// `udf`; `falls` when it has a condition.
    Trap {
        falls: bool,
    },
    /// What the analysis cannot decode: an error once it is reached.
    Undecoded(String),
}

/// A function's instructions, decoded on their own: its first instruction is its only entry.
#[derive(Clone)]
struct Decoded {
    address: Vec<u32>,
    insns: Vec<Insn>,
    /// Whether the next instruction follows without data between.
    adjacent: Vec<bool>,
    /// TBB tables whose last byte targets an instruction but may be the alignment byte after
    /// an odd number of entries: (the `tbb`, that target).
    open: Vec<(usize, usize)>,
}

/// The most tables with an open last byte in one function: each doubles the graphs to compare.
const MAX_OPEN_TABLES: usize = 6;

impl Decoded {
    fn new(
        program: &Program,
        function: &Function,
        mapping: &Mapping,
        read_word: &impl Fn(u32) -> Option<u32>,
    ) -> Option<Self> {
        let indices: Vec<usize> = program
            .by_address
            .range(function.range.clone())
            .map(|(_, &i)| i)
            .collect();
        let (&first, &last) = (indices.first()?, indices.last()?);
        // The function's own analysis: no state flows in from other functions.
        let part = program.part(first..last + 1);
        let flows = flow_analysis(&part, read_word);
        let n = part.instructions.len();
        let mut insns = Vec::with_capacity(n);
        let mut open = Vec::new();
        for (k, ins) in part.instructions.iter().enumerate() {
            let step = Step::new(ins);
            let conditional = step.mnemonic.is_conditional();
            let at = |reason: &str| {
                format!(
                    "{reason} at 0x{:08x} ({} {})",
                    ins.address, ins.op, ins.args
                )
            };
            let inside = |address: u32| -> std::result::Result<Option<usize>, String> {
                if !function.range.contains(&address) {
                    return Ok(None);
                }
                part.by_address
                    .get(&address)
                    .copied()
                    .map(Some)
                    .ok_or_else(|| at("branch into the middle of an instruction"))
            };
            let insn = match step.flow {
                _ if step.op() == "udf" => Insn::Trap { falls: conditional },
                Flow::Next if matches!(step.op(), "bl" | "blx") => {
                    let target = if step.parts.first().and_then(|p| reg(p)).is_some() {
                        Some(Target::Indirect)
                    } else {
                        crate::target(&ins.args).map(Target::Address)
                    };
                    match target {
                        Some(target) => Insn::Call {
                            target,
                            conditional,
                        },
                        None => Insn::Undecoded(at("call without a target")),
                    }
                }
                Flow::Next => Insn::Next,
                Flow::Branch(target) => {
                    let falls = conditional || matches!(step.op(), "cbz" | "cbnz");
                    match target.map(inside) {
                        None => Insn::Undecoded(at("branch without a target")),
                        Some(Err(e)) => Insn::Undecoded(e),
                        Some(Ok(Some(j))) => Insn::Jump { to: vec![j], falls },
                        Some(Ok(None)) => Insn::Tail {
                            target: Target::Address(target.unwrap()),
                            falls,
                        },
                    }
                }
                Flow::Table(_) | Flow::Computed if flows.jumps.contains_key(&k) => Insn::Jump {
                    to: flows.jumps[&k].clone(),
                    falls: conditional,
                },
                Flow::Table(width) => {
                    match table_by_extent(ins, width, &part, function, mapping, read_word) {
                        Ok((to, last)) => {
                            open.extend(last.map(|t| (k, t)));
                            Insn::Jump {
                                to,
                                falls: conditional,
                            }
                        }
                        Err(why) => Insn::Undecoded(at(&format!("table branch {why}"))),
                    }
                }
                Flow::Return => Insn::Return { falls: conditional },
                Flow::Computed => {
                    // `bx rN`: an indirect tail call, or a thunk's jump (below). Any other write
                    // to the PC is refused.
                    match step.parts.first().and_then(|p| reg(p)) {
                        Some(0..=12) if step.op() == "bx" => Insn::Tail {
                            target: Target::Indirect,
                            falls: conditional,
                        },
                        _ => Insn::Undecoded(at("computed jump")),
                    }
                }
            };
            insns.push(insn);
        }
        // A function that is straight-line code ending in `bx rN` (a long-branch thunk:
        // `movw ip, #lo; movt ip, #hi; bx ip`) jumps to the value it computes.
        if let Some((
            Insn::Tail {
                target,
                falls: false,
            },
            body,
        )) = insns.split_last_mut()
            && body.iter().all(|insn| matches!(insn, Insn::Next))
        {
            let mut state = [None; 16];
            let mut known = true;
            for ins in &part.instructions[..n - 1] {
                let step = Step::new(ins);
                let effect = crate::transfer(&step, &mut state, read_word);
                known &= !matches!(effect, crate::Effect::Unmodelled(_)) && !step.writes_back();
            }
            let last = Step::new(&part.instructions[n - 1]);
            let register = last.parts.first().and_then(|p| reg(p));
            if let (true, Some(register)) = (known, register)
                && let Some(value) = state[register]
            {
                *target = Target::Address(value & !1);
            }
        }
        let adjacent = (0..n)
            .map(|k| k + 1 < n && !part.instructions[k + 1].after_data)
            .collect();
        let address = part.instructions.iter().map(|i| i.address).collect();
        Some(Self {
            address,
            insns,
            adjacent,
            open,
        })
    }

    /// The function once for each reading of its open table bytes (entry or padding), or
    /// `None` when it has more than [`MAX_OPEN_TABLES`] of them.
    fn variants(&self) -> Option<Vec<Decoded>> {
        if self.open.len() > MAX_OPEN_TABLES {
            return None;
        }
        let variants = (0..1u32 << self.open.len()).map(|mask| {
            let mut variant = self.clone();
            variant.open.clear();
            for (bit, &(k, target)) in self.open.iter().enumerate() {
                if mask >> bit & 1 == 1
                    && let Insn::Jump { to, .. } = &mut variant.insns[k]
                {
                    to.push(target);
                }
            }
            variant
        });
        Some(variants.collect())
    }

    /// The successors of instruction `k` and whether it leaves the function to its caller (a
    /// return, or a tail call to code that may return). `returns` tells whether a call target
    /// may return.
    fn successors(
        &self,
        k: usize,
        returns: &dyn Fn(Target) -> bool,
    ) -> std::result::Result<(Vec<usize>, bool), String> {
        let next = || {
            if self.adjacent[k] {
                Ok(k + 1)
            } else {
                Err(format!(
                    "falls through its end at 0x{:08x}",
                    self.address[k]
                ))
            }
        };
        let maybe = |falls: bool| -> std::result::Result<Vec<usize>, String> {
            Ok(if falls { vec![next()?] } else { Vec::new() })
        };
        Ok(match &self.insns[k] {
            Insn::Next => (vec![next()?], false),
            Insn::Call {
                target,
                conditional,
            } => (maybe(*conditional || returns(*target))?, false),
            Insn::Jump { to, falls } => {
                let mut s = to.clone();
                s.extend(maybe(*falls)?);
                (s, false)
            }
            Insn::Tail { target, falls } => (maybe(*falls)?, returns(*target)),
            Insn::Return { falls } => (maybe(*falls)?, true),
            Insn::Trap { falls } => (maybe(*falls)?, false),
            Insn::Undecoded(e) => return Err(e.clone()),
        })
    }

    /// Whether some path from the entry may return. A function the analysis cannot decode may.
    fn may_return(&self, returns: &dyn Fn(Target) -> bool) -> bool {
        let mut seen = vec![false; self.insns.len()];
        let mut todo = vec![0];
        while let Some(k) = todo.pop() {
            if std::mem::replace(&mut seen[k], true) {
                continue;
            }
            match self.successors(k, returns) {
                Err(_) | Ok((_, true)) => return true,
                Ok((s, false)) => todo.extend(s),
            }
        }
        false
    }
}

/// The targets of an inline `tbb [pc, rN]` / `tbh [pc, rN, lsl #1]` table whose index has no
/// proven bound, from the table's extent as the assembler records it: a data mapping symbol
/// (`$d`) right after the instruction, up to the next mapping symbol. Every entry must target
/// an instruction of the function after the table. A TBB table of an odd number of entries is
/// followed by one alignment byte inside the extent, so the last byte of a TBB table is either
/// an entry or that padding: when it targets an instruction, it is returned apart, as an open
/// question for the caller.
fn table_by_extent(
    ins: &crate::Instruction,
    width: u32,
    part: &Program,
    function: &Function,
    mapping: &Mapping,
    read_word: &impl Fn(u32) -> Option<u32>,
) -> std::result::Result<(Vec<usize>, Option<usize>), String> {
    let shape = "with an operand other than [pc, rN] or [pc, rN, lsl #1]".to_string();
    let mut args = ins
        .args
        .strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .ok_or_else(|| shape.clone())?
        .split(',')
        .map(str::trim);
    if args.next().and_then(reg) != Some(15) || args.next().and_then(reg).is_none() {
        return Err(shape);
    }
    match (width, args.next(), args.next()) {
        (1, None, None) | (2, Some("lsl #1"), None) => {}
        _ => return Err(shape),
    }
    let start = ins.address + 4;
    if mapping.get(&start) != Some(&true) {
        return Err("without a proven index bound or a data mapping symbol at its table".into());
    }
    let end = mapping
        .range(start + 1..)
        .next()
        .map_or(function.range.end, |(&a, _)| a)
        .min(function.range.end);
    let length = end - start;
    if length == 0 || !length.is_multiple_of(2) {
        return Err(format!("with a table of {length} bytes"));
    }
    let mask = if width == 1 { 0xff } else { 0xffff };
    let mut targets = Vec::new();
    for entry in (start..end).step_by(width as usize) {
        let word = read_word(entry & !3).ok_or("whose table cannot be read")?;
        let target = start + 2 * ((word >> (8 * (entry % 4))) & mask);
        let index = part.by_address.get(&target).filter(|_| target >= end);
        targets.push((entry, index.copied()));
    }
    let (&(last_entry, last), entries) = targets.split_last().unwrap();
    let mut to = Vec::new();
    for &(entry, index) in entries {
        to.push(index.ok_or_else(|| {
            format!("with an entry at 0x{entry:08x} that is no instruction of the function")
        })?);
    }
    match (width, last) {
        (2, Some(index)) => {
            to.push(index);
            Ok((to, None))
        }
        (1, last) if !to.is_empty() => Ok((to, last)),
        _ => Err(format!(
            "with an entry at 0x{last_entry:08x} that is no instruction of the function"
        )),
    }
}

struct Site {
    at: usize,
    address: u32,
    target: Target,
    /// The call may not run when its instruction is reached (condition code).
    conditional: bool,
    tail: bool,
}

/// The control-flow graph of one ISRAM function, over its reachable instructions.
struct Cfg {
    succ: Vec<Vec<usize>>,
    /// Reachable instructions that leave the function to its caller.
    exits: Vec<usize>,
    /// Reachable `udf`.
    traps: Vec<usize>,
    /// Reachable calls and tail calls.
    sites: Vec<Site>,
    address: Vec<u32>,
    /// Immediate dominator of each reachable instruction (the entry is its own).
    idom: Vec<Option<usize>>,
    /// Loop head → latches and body.
    loops: BTreeMap<usize, (Vec<usize>, BTreeSet<usize>)>,
}

impl Cfg {
    fn new(
        decoded: &Decoded,
        returns: &dyn Fn(Target) -> bool,
    ) -> std::result::Result<Self, String> {
        let n = decoded.insns.len();
        let mut cfg = Cfg {
            succ: vec![Vec::new(); n],
            exits: Vec::new(),
            traps: Vec::new(),
            sites: Vec::new(),
            address: decoded.address.clone(),
            idom: Vec::new(),
            loops: BTreeMap::new(),
        };
        let mut seen = vec![false; n];
        let mut todo = vec![0];
        while let Some(k) = todo.pop() {
            if std::mem::replace(&mut seen[k], true) {
                continue;
            }
            let (mut succ, exit) = decoded.successors(k, returns)?;
            if exit {
                cfg.exits.push(k);
            }
            match decoded.insns[k] {
                Insn::Call {
                    target,
                    conditional,
                } => cfg.sites.push(Site {
                    at: k,
                    address: decoded.address[k],
                    target,
                    conditional,
                    tail: false,
                }),
                Insn::Tail { target, falls } => cfg.sites.push(Site {
                    at: k,
                    address: decoded.address[k],
                    target,
                    conditional: falls,
                    tail: true,
                }),
                Insn::Trap { .. } => cfg.traps.push(k),
                _ => {}
            }
            succ.sort_unstable();
            succ.dedup();
            todo.extend(&succ);
            cfg.succ[k] = succ;
        }
        cfg.exits.sort_unstable();
        cfg.traps.sort_unstable();
        cfg.sites.sort_by_key(|s| s.at);
        cfg.dominators();
        cfg.find_loops()?;
        Ok(cfg)
    }

    fn reachable(&self, k: usize) -> bool {
        self.idom[k].is_some()
    }

    /// Cooper, Harvey and Kennedy's iterative algorithm over a reverse postorder.
    fn dominators(&mut self) {
        let n = self.succ.len();
        let mut order = Vec::with_capacity(n);
        let mut seen = vec![false; n];
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some((k, next)) = stack.last_mut() {
            if let Some(&s) = self.succ[*k].get(*next) {
                *next += 1;
                if !seen[s] {
                    seen[s] = true;
                    stack.push((s, 0));
                }
            } else {
                order.push(*k);
                stack.pop();
            }
        }
        order.reverse();
        let mut rpo = vec![usize::MAX; n];
        for (position, &k) in order.iter().enumerate() {
            rpo[k] = position;
        }
        let mut pred = vec![Vec::new(); n];
        for &k in &order {
            for &s in &self.succ[k] {
                pred[s].push(k);
            }
        }
        let mut idom = vec![None; n];
        idom[0] = Some(0);
        let intersect = |idom: &[Option<usize>], mut a: usize, mut b: usize| {
            while a != b {
                while rpo[a] > rpo[b] {
                    a = idom[a].unwrap();
                }
                while rpo[b] > rpo[a] {
                    b = idom[b].unwrap();
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &k in order.iter().skip(1) {
                let mut new = None;
                for &p in &pred[k] {
                    if idom[p].is_some() {
                        new = Some(new.map_or(p, |d| intersect(&idom, p, d)));
                    }
                }
                if new != idom[k] {
                    idom[k] = new;
                    changed = true;
                }
            }
        }
        self.idom = idom;
    }

    /// Whether `a` dominates `b` (both reachable).
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            match self.idom[b] {
                Some(d) if d != b => b = d,
                _ => return false,
            }
        }
    }

    /// Natural loops. A retreating edge to an instruction that does not dominate its source is
    /// irreducible control flow, which is refused.
    fn find_loops(&mut self) -> std::result::Result<(), String> {
        let n = self.succ.len();
        // 0 unvisited, 1 on the DFS stack, 2 done.
        let mut color = vec![0u8; n];
        let mut stack = vec![(0usize, 0usize)];
        color[0] = 1;
        while let Some((k, next)) = stack.last_mut() {
            let k = *k;
            if let Some(&s) = self.succ[k].get(*next) {
                *next += 1;
                match color[s] {
                    0 => {
                        color[s] = 1;
                        stack.push((s, 0));
                    }
                    1 if !self.dominates(s, k) => {
                        return Err(format!(
                            "irreducible control flow: 0x{:08x} -> 0x{:08x}",
                            self.address[k], self.address[s]
                        ));
                    }
                    _ => {}
                }
            } else {
                color[k] = 2;
                stack.pop();
            }
        }
        let pred = self.predecessors();
        let mut loops: BTreeMap<usize, (Vec<usize>, BTreeSet<usize>)> = BTreeMap::new();
        for u in (0..n).filter(|&k| self.reachable(k)) {
            for &h in &self.succ[u] {
                if !self.dominates(h, u) {
                    continue;
                }
                let (latches, body) = loops.entry(h).or_default();
                latches.push(u);
                body.insert(h);
                let mut todo = vec![u];
                while let Some(x) = todo.pop() {
                    if body.insert(x) {
                        todo.extend(&pred[x]);
                    }
                }
            }
        }
        self.loops = loops;
        Ok(())
    }

    fn predecessors(&self) -> Vec<Vec<usize>> {
        let mut pred = vec![Vec::new(); self.succ.len()];
        for k in (0..self.succ.len()).filter(|&k| self.reachable(k)) {
            for &s in &self.succ[k] {
                pred[s].push(k);
            }
        }
        pred
    }

    /// Whether `k` runs on every invocation that returns to the caller.
    fn every_invocation(&self, k: usize) -> bool {
        !self.exits.is_empty() && self.exits.iter().all(|&e| self.dominates(k, e))
    }

    /// The loop, if any, on whose every completed iteration `k` runs: `k` dominates every
    /// latch.
    fn hot_loop(&self, k: usize) -> Option<u32> {
        self.loops
            .iter()
            .find(|(_, (latches, body))| {
                body.contains(&k) && latches.iter().all(|&l| self.dominates(k, l))
            })
            .map(|(&h, _)| self.address[h])
    }
}

/// Where an invocation of a function can end, as [`Image::ends`] finds it.
struct Ends {
    /// The invocation may end at this instruction: a return or tail call to the caller, a
    /// trap, or a call or tail call that may not return.
    end: Vec<bool>,
    /// The invocation may end here without returning to its caller.
    stop: Vec<bool>,
    /// Some path from this instruction reaches an end: a loop without one never finishes.
    finish: Vec<bool>,
}

impl Ends {
    /// Whether every invocation runs `k`: no end, and no loop that cannot finish, is reachable
    /// from the entry without passing `k`.
    fn unavoidable(&self, cfg: &Cfg, k: usize) -> bool {
        let mut seen = vec![false; cfg.succ.len()];
        let mut todo = vec![0];
        while let Some(n) = todo.pop() {
            if n == k || std::mem::replace(&mut seen[n], true) {
                continue;
            }
            if self.end[n] || !self.finish[n] {
                return false;
            }
            todo.extend(&cfg.succ[n]);
        }
        true
    }

    /// Whether some invocation may not return: it can reach a trap, a call that may not return
    /// or a loop that cannot finish.
    fn diverges(&self, cfg: &Cfg) -> bool {
        (0..cfg.succ.len()).any(|n| cfg.reachable(n) && (self.stop[n] || !self.finish[n]))
    }
}

/// Where a call lands, after a long-branch thunk.
enum Callee {
    /// The entry address of an ISRAM function.
    Isram(u32),
    Outside(u32),
    Indirect,
}

/// In which sense a call runs every time: on every invocation that returns (a completed loop
/// iteration returns from its calls), or on every invocation (a handler entry).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Every {
    Returning,
    Invocation,
}

/// The calls leaving ISRAM that an ISRAM function makes every time: (site, callee), `None` for
/// an indirect call.
type Calls = Vec<(u32, Option<String>)>;

/// What a function contributes to the result, compared across the readings of its open table
/// bytes.
#[derive(PartialEq)]
struct Summary {
    sites: Vec<SiteSummary>,
    loops: bool,
    returns: bool,
    diverges: bool,
}

/// A site as the result sees it.
#[derive(PartialEq)]
struct SiteSummary {
    address: u32,
    target: Target,
    conditional: bool,
    tail: bool,
    /// The loop on whose every completed iteration it runs.
    hot_loop: Option<u32>,
    every_returning: bool,
    every_invocation: bool,
}

struct Image<'a> {
    isram: Range<u32>,
    /// ISRAM functions other than thunks, by entry address.
    cfgs: BTreeMap<u32, (&'a str, Cfg)>,
    /// ISRAM long-branch thunks: entry → target.
    thunks: BTreeMap<u32, u32>,
    /// A name for every function entry.
    names: BTreeMap<u32, &'a str>,
    /// Entries of the decoded functions, and of those that may return.
    decoded: BTreeSet<u32>,
    returning: BTreeSet<u32>,
}

impl Image<'_> {
    fn returns(&self, target: Target) -> bool {
        match target {
            Target::Indirect => true,
            Target::Address(a) => !self.decoded.contains(&a) || self.returning.contains(&a),
        }
    }

    fn resolve(&self, name: &str, site: &Site) -> Result<Callee> {
        let Target::Address(mut address) = site.target else {
            return Ok(Callee::Indirect);
        };
        if let Some(&target) = self.thunks.get(&address) {
            address = target;
        }
        if !self.isram.contains(&address) {
            Ok(Callee::Outside(address))
        } else if self.cfgs.contains_key(&address) {
            Ok(Callee::Isram(address))
        } else {
            Err(refuse(
                name,
                format!(
                    "{} at 0x{:08x} to 0x{address:08x} in ISRAM, which is not the start of a \
                     sized function",
                    if site.tail { "branch" } else { "call" },
                    site.address
                ),
            ))
        }
    }

    fn name(&self, address: u32) -> String {
        self.names
            .get(&address)
            .map_or_else(|| format!("0x{address:08x}"), |n| n.to_string())
    }

    /// Where an invocation of `cfg` can end; `diverges` memoises the ISRAM callees.
    fn ends(
        &self,
        name: &str,
        cfg: &Cfg,
        diverges: &mut BTreeMap<u32, Option<bool>>,
    ) -> Result<Ends> {
        let n = cfg.succ.len();
        let mut stop = vec![false; n];
        for &t in &cfg.traps {
            stop[t] = true;
        }
        for k in (0..n).filter(|&k| cfg.reachable(k)) {
            stop[k] |= cfg.succ[k].is_empty() && !cfg.exits.contains(&k);
        }
        for site in &cfg.sites {
            let callee_diverges = match self.resolve(name, site)? {
                Callee::Isram(g) => self.diverges(g, diverges)?,
                _ => false,
            };
            stop[site.at] |= !self.returns(site.target) || callee_diverges;
        }
        let mut end = stop.clone();
        for &e in &cfg.exits {
            end[e] = true;
        }
        let pred = cfg.predecessors();
        let mut finish = vec![false; n];
        let mut todo: Vec<usize> = (0..n).filter(|&k| end[k] && cfg.reachable(k)).collect();
        while let Some(k) = todo.pop() {
            if !std::mem::replace(&mut finish[k], true) {
                todo.extend(&pred[k]);
            }
        }
        Ok(Ends { end, stop, finish })
    }

    /// Whether some invocation of the ISRAM function at `address` may not return. Recursion
    /// may not.
    fn diverges(&self, address: u32, memo: &mut BTreeMap<u32, Option<bool>>) -> Result<bool> {
        match memo.get(&address) {
            Some(Some(done)) => return Ok(*done),
            Some(None) => return Ok(true),
            None => {}
        }
        memo.insert(address, None);
        let (name, cfg) = &self.cfgs[&address];
        let diverges = self.ends(name, cfg, memo)?.diverges(cfg);
        memo.insert(address, Some(diverges));
        Ok(diverges)
    }

    fn summary(
        &self,
        name: &str,
        cfg: &Cfg,
        returns: bool,
        diverges: &mut BTreeMap<u32, Option<bool>>,
    ) -> Result<Summary> {
        let ends = self.ends(name, cfg, diverges)?;
        Ok(Summary {
            sites: cfg
                .sites
                .iter()
                .map(|s| SiteSummary {
                    address: s.address,
                    target: s.target,
                    conditional: s.conditional,
                    tail: s.tail,
                    hot_loop: cfg.hot_loop(s.at),
                    every_returning: cfg.every_invocation(s.at),
                    every_invocation: ends.unavoidable(cfg, s.at),
                })
                .collect(),
            loops: !cfg.loops.is_empty(),
            returns,
            diverges: ends.diverges(cfg),
        })
    }

    /// The calls leaving ISRAM that the ISRAM function at `address` makes every time, in the
    /// sense of `every`. `path` holds the functions whose calls are being collected: reaching
    /// one of them again is recursion through calls that run every time, which a summary per
    /// function cannot express, and is refused.
    fn every(
        &self,
        address: u32,
        every: Every,
        memo: &mut BTreeMap<(u32, Every), Calls>,
        path: &mut Vec<u32>,
        diverges: &mut BTreeMap<u32, Option<bool>>,
    ) -> Result<Calls> {
        if let Some(done) = memo.get(&(address, every)) {
            return Ok(done.clone());
        }
        if let Some(from) = path.iter().position(|&f| f == address) {
            let cycle: Vec<String> = path[from..]
                .iter()
                .chain([&address])
                .map(|f| demangle(self.cfgs[f].0))
                .collect();
            return Err(refuse(
                self.cfgs[&address].0,
                format!(
                    "recursive calls between ISRAM functions on every invocation: {}",
                    cycle.join(" -> ")
                ),
            ));
        }
        path.push(address);
        let (name, cfg) = &self.cfgs[&address];
        let ends = self.ends(name, cfg, diverges)?;
        let mut out = Vec::new();
        for site in &cfg.sites {
            let runs = match every {
                Every::Returning => cfg.every_invocation(site.at),
                Every::Invocation => ends.unavoidable(cfg, site.at),
            };
            if site.conditional || !runs {
                continue;
            }
            match self.resolve(name, site)? {
                Callee::Outside(a) => out.push((site.address, Some(self.name(a)))),
                Callee::Indirect => out.push((site.address, None)),
                Callee::Isram(g) => out.extend(self.every(g, every, memo, path, diverges)?),
            }
        }
        path.pop();
        memo.insert((address, every), out.clone());
        Ok(out)
    }

    /// Refuses a cycle of direct tail calls between ISRAM functions: each turn of it is a loop
    /// that no function's own graph contains.
    fn refuse_tail_cycles(&self) -> Result<()> {
        let mut edges: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&address, (name, cfg)) in &self.cfgs {
            for site in cfg.sites.iter().filter(|s| s.tail) {
                if let Callee::Isram(g) = self.resolve(name, site)? {
                    edges.entry(address).or_default().push(g);
                }
            }
        }
        // 1 on the DFS path, 2 done.
        let mut color: BTreeMap<u32, u8> = BTreeMap::new();
        for &root in edges.keys() {
            if color.contains_key(&root) {
                continue;
            }
            let mut path = vec![(root, 0usize)];
            color.insert(root, 1);
            while let Some(&mut (f, ref mut next)) = path.last_mut() {
                let Some(&g) = edges.get(&f).and_then(|e| e.get(*next)) else {
                    color.insert(f, 2);
                    path.pop();
                    continue;
                };
                *next += 1;
                match color.get(&g) {
                    None => {
                        color.insert(g, 1);
                        path.push((g, 0));
                    }
                    Some(1) => {
                        let from = path.iter().position(|&(h, _)| h == g).unwrap();
                        let cycle: Vec<String> = path[from..]
                            .iter()
                            .chain([&(g, 0)])
                            .map(|&(h, _)| demangle(self.cfgs[&h].0))
                            .collect();
                        return Err(refuse(
                            self.cfgs[&g].0,
                            format!(
                                "direct tail calls form a cycle between ISRAM functions: {}",
                                cycle.join(" -> ")
                            ),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(())
    }
}

fn refuse(name: &str, why: String) -> Box<dyn std::error::Error> {
    format!(
        "cannot decode the control flow of ISRAM function {}: {why}",
        demangle(name)
    )
    .into()
}

/// The hot exits of the ISRAM functions among `functions` (every function symbol of the
/// image with a size). `handlers` are the vector table entries with a description each;
/// `mapping` the mapping symbols; `read_word` reads immutable image words (switch tables).
pub(crate) fn analyse(
    program: &Program,
    functions: &[Function],
    isram: Range<u32>,
    handlers: &BTreeMap<u32, String>,
    mapping: &Mapping,
    read_word: impl Fn(u32) -> Option<u32>,
) -> Result<HotExits> {
    // Merged symbols: the smallest name, so the output is stable.
    let mut names: BTreeMap<u32, &str> = BTreeMap::new();
    let mut extents: BTreeMap<u32, &Function> = BTreeMap::new();
    for f in functions {
        let name = names.entry(f.range.start).or_insert(&f.name);
        if f.name.as_str() <= *name {
            *name = &f.name;
            extents.insert(f.range.start, f);
        }
    }
    let decoded: BTreeMap<u32, Decoded> = extents
        .iter()
        .filter_map(|(&a, f)| Some((a, Decoded::new(program, f, mapping, &read_word)?)))
        .collect();
    let variants: BTreeMap<u32, Option<Vec<Decoded>>> =
        decoded.iter().map(|(&a, d)| (a, d.variants())).collect();
    // Functions that may return: the least fixed point, so a function outside it cannot return
    // (panics, `-> !` loops). A call to it does not continue at the next instruction. A
    // function with open table bytes may return when one of its readings may.
    let mut returning = BTreeSet::new();
    let returns_with = |returning: &BTreeSet<u32>, target: Target| match target {
        Target::Indirect => true,
        Target::Address(a) => !decoded.contains_key(&a) || returning.contains(&a),
    };
    loop {
        let may_return = |target: Target| returns_with(&returning, target);
        let more: Vec<u32> = variants
            .iter()
            .filter(|(a, v)| {
                !returning.contains(*a)
                    && v.as_ref()
                        .is_none_or(|v| v.iter().any(|d| d.may_return(&may_return)))
            })
            .map(|(&a, _)| a)
            .collect();
        if more.is_empty() {
            break;
        }
        returning.extend(more);
    }
    let returns = |target: Target| returns_with(&returning, target);
    let is_thunk = |name: &str| {
        crate::isram::THUNK_PREFIXES
            .iter()
            .any(|p| name.starts_with(p))
    };
    let mut image = Image {
        isram: isram.clone(),
        cfgs: BTreeMap::new(),
        thunks: BTreeMap::new(),
        names,
        decoded: decoded.keys().copied().collect(),
        returning: returning.clone(),
    };
    // The other readings of functions with open table bytes: (graph, may return).
    let mut readings: BTreeMap<u32, Vec<(Cfg, bool)>> = BTreeMap::new();
    for (&address, f) in extents.iter().filter(|(a, _)| isram.contains(*a)) {
        let readings_of = variants
            .get(&address)
            .ok_or_else(|| refuse(&f.name, "no decoded instructions".into()))?
            .as_ref()
            .ok_or_else(|| {
                refuse(
                    &f.name,
                    format!(
                        "more than {MAX_OPEN_TABLES} TBB tables whose last byte may be an \
                         entry or alignment padding"
                    ),
                )
            })?;
        let mut cfgs = readings_of
            .iter()
            .map(|d| Ok((Cfg::new(d, &returns)?, d.may_return(&returns))))
            .collect::<std::result::Result<Vec<_>, String>>()
            .map_err(|why| refuse(&f.name, why))?;
        let (cfg, _) = cfgs.remove(0);
        if is_thunk(&f.name) {
            // `movw ip, #lo; movt ip, #hi; bx ip`: one tail call to a proven address.
            let target = match cfg.sites.as_slice() {
                [
                    Site {
                        target: Target::Address(target),
                        conditional: false,
                        ..
                    },
                ] => *target,
                _ => return Err(refuse(&f.name, "thunk target not proven".into())),
            };
            image.thunks.insert(address, target);
        } else {
            image.cfgs.insert(address, (f.name.as_str(), cfg));
            if !cfgs.is_empty() {
                readings.insert(address, cfgs);
            }
        }
    }
    // Every ISRAM entry the code or a vector reaches must be a function's start.
    for (&address, why) in handlers {
        if isram.contains(&address) && !image.cfgs.contains_key(&address) {
            return Err(format!(
                "cannot decode the control flow of ISRAM: {why} enters ISRAM at \
                 0x{address:08x}, which is not the start of a sized function"
            )
            .into());
        }
    }
    for (name, cfg) in image.cfgs.values().map(|(n, c)| (*n, c)).chain(
        readings
            .iter()
            .flat_map(|(a, r)| r.iter().map(|(c, _)| (image.cfgs[a].0, c))),
    ) {
        for site in &cfg.sites {
            image.resolve(name, site)?;
        }
    }
    // Direct calls and branches from shared-SRAM code into ISRAM, a long-branch thunk's
    // included: the same rule.
    for (&address, d) in decoded.iter().filter(|(a, _)| !isram.contains(*a)) {
        for (k, insn) in d.insns.iter().enumerate() {
            let (Insn::Call {
                target: Target::Address(target),
                ..
            }
            | Insn::Tail {
                target: Target::Address(target),
                ..
            }) = *insn
            else {
                continue;
            };
            if isram.contains(&target)
                && !image.cfgs.contains_key(&target)
                && !image.thunks.contains_key(&target)
            {
                return Err(format!(
                    "cannot decode the control flow of ISRAM: {} at 0x{:08x} in shared-SRAM \
                     function {} to 0x{target:08x} in ISRAM, which is not the start of a sized \
                     function",
                    if matches!(insn, Insn::Tail { .. }) {
                        "branch"
                    } else {
                        "call"
                    },
                    d.address[k],
                    demangle(image.names[&address])
                )
                .into());
            }
        }
    }
    for (&thunk, &target) in &image.thunks {
        if isram.contains(&target) && !image.cfgs.contains_key(&target) {
            return Err(refuse(
                image.names[&thunk],
                format!(
                    "thunk to 0x{target:08x} in ISRAM, which is not the start of a sized function"
                ),
            ));
        }
    }
    // Open table bytes must not change the result.
    let mut diverges = BTreeMap::new();
    for (address, others) in &readings {
        let (name, cfg) = &image.cfgs[address];
        let first = image.summary(name, cfg, returning.contains(address), &mut diverges)?;
        for (other, returns) in others {
            if image.summary(name, other, *returns, &mut diverges)? != first {
                let open = &decoded[address].open;
                let tables: Vec<String> = open
                    .iter()
                    .map(|&(k, _)| format!("0x{:08x}", decoded[address].address[k]))
                    .collect();
                return Err(refuse(
                    name,
                    format!(
                        "the last byte of the TBB table at {} may be an entry or alignment \
                         padding, and the result depends on which",
                        tables.join(", ")
                    ),
                ));
            }
        }
    }
    image.refuse_tail_cycles()?;
    let mut memo = BTreeMap::new();
    let mut found: BTreeMap<(String, Option<String>, u32), HotExit> = BTreeMap::new();
    for (&address, (name, cfg)) in &image.cfgs {
        let handler = handlers.contains_key(&address);
        if cfg.loops.is_empty() && !handler {
            continue;
        }
        let ends = image.ends(name, cfg, &mut diverges)?;
        for site in cfg.sites.iter().filter(|s| !s.conditional) {
            let (context, every) = match cfg.hot_loop(site.at) {
                Some(head) => (Context::Loop(head), Every::Returning),
                None if handler && ends.unavoidable(cfg, site.at) => {
                    (Context::Handler, Every::Invocation)
                }
                None => continue,
            };
            let calls: Vec<(Option<String>, u32, Option<String>)> =
                match image.resolve(name, site)? {
                    Callee::Outside(a) => vec![(None, site.address, Some(image.name(a)))],
                    Callee::Indirect => vec![(None, site.address, None)],
                    Callee::Isram(g) => {
                        let via = image.cfgs[&g].0.to_string();
                        image
                            .every(g, every, &mut memo, &mut Vec::new(), &mut diverges)?
                            .into_iter()
                            .map(|(s, c)| (Some(via.clone()), s, c))
                            .collect()
                    }
                };
            for (via, site, callee) in calls {
                found
                    .entry((name.to_string(), via.clone(), site))
                    .or_insert(HotExit {
                        function: name.to_string(),
                        via,
                        site,
                        callee,
                        context,
                    });
            }
        }
    }
    let (indirect, direct) = found.into_values().partition(|e| e.callee.is_none());
    Ok(HotExits { direct, indirect })
}

#[cfg(test)]
mod tests;
