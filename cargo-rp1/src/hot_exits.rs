//! Hot exits: calls that leave ISRAM on every iteration of a loop in ISRAM, or on every entry of
//! an interrupt handler in ISRAM.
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
//! - it dominates every back-edge source (latch) of a loop that contains it: every complete
//!   iteration runs it; or
//! - its function is a vector handler and it dominates every exit of the handler: every entry
//!   runs it.
//!
//! A call or tail call to another ISRAM function brings along that function's calls that run
//! on every invocation (they dominate every exit), through any depth. A hot call leaves ISRAM
//! when its target, after a long-branch thunk, is outside ISRAM. An indirect call (`blx rN`,
//! `bx rN`) is counted separately: its target is not known. Like the other instruction checks,
//! the analysis takes `bx rN` for a jump out of the function (a tail call), as compilers emit
//! it, and a function as entered at its first instruction only.
//!
//! A call to a function that cannot return ends its path. Which functions cannot return is the
//! least fixed point over every function of the image: a function may return when one of its
//! returns or tail calls is reachable through calls that may return, or when the analysis
//! cannot decode it. Panics end in such functions without a trap after the call, and their
//! fall-through would otherwise add paths that do not exist.
//!
//! A `TBB`/`TBH` table is read with the index bound the register analysis proves; without one,
//! from the layout the compiler emits (`layout_table`). The analysis refuses rather than
//! guesses: an ISRAM function whose control flow it cannot decode (a table it cannot read,
//! another write to the PC, irreducible control flow, a branch into the middle of an
//! instruction, code running into data) is an error that names the function. A call behind a
//! condition that is always true at run time, and a loop that is itself in shared SRAM, are
//! outside what it sees.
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
    /// Every iteration of the loop with this head address.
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
            Context::Loop(head) => format!("every iteration of the loop at 0x{head:08x}"),
            Context::Handler => "every entry of the handler".to_string(),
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

/// Where a call or tail call goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Address(u32),
    Indirect,
}

/// One instruction, by what it does to control flow. Indices are into the function's own
/// instructions.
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
    /// `udf`.
    Trap,
    /// What the analysis cannot decode: an error once it is reached.
    Undecoded(String),
}

/// A function's instructions, decoded on their own: its first instruction is its only entry.
struct Decoded {
    address: Vec<u32>,
    insns: Vec<Insn>,
    /// Whether the next instruction follows without data between.
    adjacent: Vec<bool>,
}

impl Decoded {
    fn new(
        program: &Program,
        function: &Function,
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
                _ if step.op() == "udf" => Insn::Trap,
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
                Flow::Table(width) => match layout_table(ins, width, &part, function, read_word) {
                    Some(to) => Insn::Jump {
                        to,
                        falls: conditional,
                    },
                    None => Insn::Undecoded(at("table branch that cannot be decoded")),
                },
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
        })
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
            Insn::Trap => (Vec::new(), false),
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
/// proven bound, from the layout the compiler emits: the table follows the instruction and the
/// case code follows the table, and every target is forward of the table. So the entries run
/// from the table start up to the lowest target read so far; an entry that points back into the
/// table is the alignment byte after the last one. `None` when a target is not an instruction
/// of the function or the table cannot be read.
fn layout_table(
    ins: &crate::Instruction,
    width: u32,
    part: &Program,
    function: &Function,
    read_word: &impl Fn(u32) -> Option<u32>,
) -> Option<Vec<usize>> {
    let mut args = ins
        .args
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split(',')
        .map(str::trim);
    if reg(args.next()?)? != 15 {
        return None;
    }
    reg(args.next()?)?;
    match (width, args.next(), args.next()) {
        (1, None, None) | (2, Some("lsl #1"), None) => {}
        _ => return None,
    }
    let base = ins.address.checked_add(4)?;
    let mut end = function.range.end;
    let mut targets = Vec::new();
    for index in 0.. {
        let entry = base.checked_add(width * index)?;
        if entry >= end {
            break;
        }
        let word = read_word(entry & !3)?;
        let mask = if width == 1 { 0xff } else { 0xffff };
        if width == 2 && entry % 2 != 0 {
            return None;
        }
        let target = base.checked_add(2 * ((word >> (8 * (entry % 4))) & mask))?;
        if target < entry + width {
            break;
        }
        targets.push(*part.by_address.get(&target)?);
        end = end.min(target);
    }
    (!targets.is_empty()).then_some(targets)
}

struct Site {
    at: usize,
    address: u32,
    target: Target,
    /// The call may not run when its instruction is reached (condition code).
    conditional: bool,
}

/// The control-flow graph of one ISRAM function, over its reachable instructions.
struct Cfg {
    succ: Vec<Vec<usize>>,
    /// Reachable instructions that leave the function to its caller.
    exits: Vec<usize>,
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
                }),
                Insn::Tail { target, falls } => cfg.sites.push(Site {
                    at: k,
                    address: decoded.address[k],
                    target,
                    conditional: falls,
                }),
                _ => {}
            }
            succ.sort_unstable();
            succ.dedup();
            todo.extend(&succ);
            cfg.succ[k] = succ;
        }
        cfg.exits.sort_unstable();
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
        let mut pred = vec![Vec::new(); n];
        for k in (0..n).filter(|&k| self.reachable(k)) {
            for &s in &self.succ[k] {
                pred[s].push(k);
            }
        }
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

    /// Whether `k` runs on every invocation that returns to the caller.
    fn every_invocation(&self, k: usize) -> bool {
        !self.exits.is_empty() && self.exits.iter().all(|&e| self.dominates(k, e))
    }

    /// The first context in which the instruction `k` runs every time, if any.
    fn hot_context(&self, k: usize, handler: bool) -> Option<Context> {
        let in_loop = self.loops.iter().find(|(_, (latches, body))| {
            body.contains(&k) && latches.iter().all(|&l| self.dominates(k, l))
        });
        match in_loop {
            Some((&h, _)) => Some(Context::Loop(self.address[h])),
            None => (handler && self.every_invocation(k)).then_some(Context::Handler),
        }
    }
}

/// Where a call lands, after a long-branch thunk.
enum Callee {
    /// The entry address of an ISRAM function.
    Isram(u32),
    Outside(u32),
    Indirect,
}

/// The calls leaving ISRAM that an ISRAM function makes on every invocation: (site, callee),
/// `None` for an indirect call.
type Every = Vec<(u32, Option<String>)>;

struct Image<'a> {
    isram: Range<u32>,
    /// ISRAM functions other than thunks, by entry address.
    cfgs: BTreeMap<u32, (&'a str, Cfg)>,
    /// ISRAM long-branch thunks: entry → target.
    thunks: BTreeMap<u32, u32>,
    /// A name for every function entry.
    names: BTreeMap<u32, &'a str>,
}

impl Image<'_> {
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
                    "call at 0x{:08x} to 0x{address:08x} in ISRAM, which is not a function entry",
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

    fn every(&self, address: u32, memo: &mut BTreeMap<u32, Option<Every>>) -> Result<Every> {
        match memo.get(&address) {
            Some(Some(done)) => return Ok(done.clone()),
            // Recursion: the outer invocation collects the calls.
            Some(None) => return Ok(Vec::new()),
            None => {}
        }
        memo.insert(address, None);
        let (name, cfg) = &self.cfgs[&address];
        let mut out = Vec::new();
        for site in &cfg.sites {
            if site.conditional || !cfg.every_invocation(site.at) {
                continue;
            }
            match self.resolve(name, site)? {
                Callee::Outside(a) => out.push((site.address, Some(self.name(a)))),
                Callee::Indirect => out.push((site.address, None)),
                Callee::Isram(g) => out.extend(self.every(g, memo)?),
            }
        }
        memo.insert(address, Some(out.clone()));
        Ok(out)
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
/// image). `handlers` are the vector table entries; `read_word` reads immutable image words
/// (switch tables).
pub(crate) fn analyse(
    program: &Program,
    functions: &[Function],
    isram: Range<u32>,
    handlers: &BTreeSet<u32>,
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
        .filter_map(|(&a, f)| Some((a, Decoded::new(program, f, &read_word)?)))
        .collect();
    // Functions that may return: the least fixed point, so a function outside it cannot return
    // (panics, `-> !` loops). A call to it does not continue at the next instruction.
    let mut returning = BTreeSet::new();
    loop {
        let may_return = |target: Target| match target {
            Target::Indirect => true,
            Target::Address(a) => !decoded.contains_key(&a) || returning.contains(&a),
        };
        let more: Vec<u32> = decoded
            .iter()
            .filter(|(a, d)| !returning.contains(*a) && d.may_return(&may_return))
            .map(|(&a, _)| a)
            .collect();
        if more.is_empty() {
            break;
        }
        returning.extend(more);
    }
    let returns = |target: Target| match target {
        Target::Indirect => true,
        Target::Address(a) => !decoded.contains_key(&a) || returning.contains(&a),
    };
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
    };
    for (&address, f) in extents.iter().filter(|(a, _)| isram.contains(*a)) {
        let d = decoded
            .get(&address)
            .ok_or_else(|| refuse(&f.name, "no decoded instructions".into()))?;
        let cfg = Cfg::new(d, &returns).map_err(|why| refuse(&f.name, why))?;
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
        }
    }
    let mut memo = BTreeMap::new();
    let mut found: BTreeMap<(String, Option<String>, u32), HotExit> = BTreeMap::new();
    for (&address, (name, cfg)) in &image.cfgs {
        let handler = handlers.contains(&address);
        if cfg.loops.is_empty() && !handler {
            continue;
        }
        for site in cfg.sites.iter().filter(|s| !s.conditional) {
            let Some(context) = cfg.hot_context(site.at, handler) else {
                continue;
            };
            let calls: Vec<(Option<String>, u32, Option<String>)> =
                match image.resolve(name, site)? {
                    Callee::Outside(a) => vec![(None, site.address, Some(image.name(a)))],
                    Callee::Indirect => vec![(None, site.address, None)],
                    Callee::Isram(g) => {
                        let via = image.cfgs[&g].0.to_string();
                        image
                            .every(g, &mut memo)?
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
