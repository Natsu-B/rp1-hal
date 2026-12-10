//! Hot exits: calls that leave ISRAM on every completed iteration of a loop in an ISRAM
//! function, or on every entry of an interrupt handler in ISRAM that returns.
//!
//! The automatic ISRAM plan ([`crate::isram`]) leaves `#[cold]`, `#[resident]`, panic and
//! formatting code and pre-ISRAM code in shared SRAM. A direct call from an ISRAM loop to such a
//! function is cheap only when the loop rarely takes it; when the call runs on every iteration,
//! the loop fetches from shared SRAM every time. That is the pattern of two regressions this
//! check finds again: a terminal relay and a baseline probe marked `#[cold]` but called on
//! every iteration of their service loops.
//!
//! Each function in `.isram` gets a control-flow graph of its own instructions, with its
//! dominators and natural loops (the back edges to one head form one loop). A call site that
//! is unconditional is hot when
//! - it dominates every back-edge source (latch) of a natural loop of its function that
//!   contains it: every completed iteration runs it (a last iteration that leaves the loop
//!   before its latch may not); or
//! - its function is a vector handler and it dominates every return of the handler (a return,
//!   or a tail call to code that may return): every entry that returns runs it. Paths that end
//!   abnormally (a trap, a call that cannot return, a loop without an exit) are not entries that
//!   return and do not hide a call. A handler that cannot return at all is judged by where it
//!   stops instead: a call is hot when it dominates every trap and call that cannot return, the
//!   conditional ones included (they stop on their taken edge), and the head of every loop from
//!   which no stop can be reached (a park loop).
//!
//! A conditional tail call runs only on its taken edge, which ends the invocation: it is hot
//! when that edge is the only end, as `it ne; bxne r3; udf` is when the null callback traps.
//! A fall-through that can return as well is a bypass.
//!
//! A call site is a candidate when it is unconditional and, for a natural loop that contains it,
//! dominates a latch, and every other latch either dominates it (its back edge is taken before
//! the call is reached) or ends a retry arm (a chain of `wfe`, `wfi`, `nop`, `yield` and branches
//! from a branch that dominates the call). Every iteration through the latch it dominates runs
//! it. The graph cannot tell a wait for an event from a counter or a filter, so candidates are
//! counted apart from hot exits. A latch whose arm does work (`if !x { n += 1; continue }`)
//! puts the call in neither kind.
//!
//! A call or tail call to another ISRAM function brings along that function's calls that run
//! on every invocation in the same sense (dominating every return of the callee, or every place
//! where it stops when it cannot return), through any depth. A call to an ISRAM callee that
//! cannot return is an end of the caller's path. A call outside ISRAM may not return only when
//! the analysis below proves that it cannot. A hot call leaves ISRAM when its target, after a
//! long-branch thunk, is outside ISRAM. An indirect call (`blx rN`, `bx rN`) in a hot position
//! is counted apart: its target is not known, so it is counted whatever it calls. Like the other
//! instruction checks, the analysis takes `bx rN` for a jump out of the function (a tail call),
//! as compilers emit it, and a function as entered at its first instruction only.
//!
//! Vector handlers outside ISRAM are listed: such a handler runs from shared SRAM on every
//! entry. It is counted unless it is in the declared shared-SRAM region (`__scold..__ecold`,
//! where `#[interrupt(.., sram)]`, `#[resident]` and `#[cold]` put code) or a park handler
//! ([`HandlerKind::Park`]: it only sets up a frame and waits in a loop); those are listed as not
//! counted.
//!
//! Recursion that passes through an ISRAM function (direct calls and tail calls the entries
//! reach, through shared-SRAM functions as well) is refused, not analysed: each level is a turn
//! of a loop that no function's own graph contains. Recursion through indirect calls is not
//! seen.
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
//! not a proof against adversarial layouts. It sees calls only: loads and stores to shared
//! SRAM (tables, literals, statics) on hot paths are not counted.
//!
//! The analysis refuses rather than guesses: an ISRAM function whose control flow it cannot
//! decode (a table it cannot read, another write to the PC, irreducible control flow, a branch
//! into the middle of an instruction, code running into data, a call or vector into ISRAM that
//! is not the start of a sized function, from ISRAM or from shared-SRAM code, recursion through
//! ISRAM) is an error that names it. A call behind a condition that is always true at run time,
//! and a loop that is itself in shared SRAM, are outside what it sees.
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
    /// Every entry of the handler that returns.
    Handler,
    /// Every entry of a handler that cannot return, on every path to where it stops.
    HandlerStops,
    /// A candidate: every iteration of the loop with head `head` that takes the back edge from
    /// `latch`, in a loop whose other back edges are taken before the call or only wait.
    Candidate { head: u32, latch: u32 },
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
            Context::Handler => "every entry of the handler that returns".to_string(),
            Context::HandlerStops => "every entry of the handler, on every path to where it \
                                      stops: it cannot return"
                .to_string(),
            Context::Candidate { head, latch } => format!(
                "candidate: every iteration of the loop at 0x{head:08x} through the back edge \
                 at 0x{latch:08x}, whose other back edges are taken before the call or only wait"
            ),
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

/// A vector handler outside ISRAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideHandler {
    /// The function at the handler's address, or the address.
    pub function: String,
    pub address: u32,
    /// The first vector that holds it.
    pub vector: String,
    pub kind: HandlerKind,
}

/// Whether a handler outside ISRAM is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandlerKind {
    /// Counted: neither declared nor a park handler.
    Counted,
    /// In the declared shared-SRAM region (`#[interrupt(.., sram)]`, `#[resident]`, `#[cold]`).
    Declared,
    /// A park handler: its reachable instructions only set up a frame (`push`, register `mov`)
    /// and wait in a loop (`wfe`, `wfi`, `nop`, `yield`, unconditional branches inside it), as
    /// rp1-rt's `__rp1_default` does. It is entered once and never leaves.
    Park,
}

impl OutsideHandler {
    /// `function at 0x... (vector)`, demangled, after what the kind means when it is not
    /// counted.
    pub fn line(&self) -> String {
        let kind = match self.kind {
            HandlerKind::Counted => "",
            HandlerKind::Declared => "declared shared-SRAM handler, not counted: ",
            HandlerKind::Park => "park handler, not counted: ",
        };
        format!(
            "{kind}{} at 0x{:08x} ({})",
            demangle(&self.function),
            self.address,
            self.vector
        )
    }
}

/// The hot calls of an image, each (function, via, site) once, and its vector handlers
/// outside ISRAM.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HotExits {
    /// Direct calls, tail calls and calls through a long-branch thunk to code outside ISRAM,
    /// on every completed loop iteration or every handler entry that returns.
    pub direct: Vec<HotExit>,
    /// Indirect calls and tail calls in the same positions, whose callee is not known.
    pub indirect: Vec<HotExit>,
    /// Candidates: calls leaving ISRAM, direct or indirect, on every loop iteration through
    /// some back edges ([`Context::Candidate`]).
    pub candidates: Vec<HotExit>,
    /// Vector handlers outside ISRAM, counted or not ([`HandlerKind`]).
    pub handlers: Vec<OutsideHandler>,
}

impl HotExits {
    /// The counted kinds, in the order of [`Limits::KEYS`]: their count and one line each.
    pub fn kinds(&self) -> [(usize, Vec<String>); 4] {
        let lines = |exits: &[HotExit]| exits.iter().map(HotExit::line).collect();
        [
            (self.direct.len(), lines(&self.direct)),
            (self.indirect.len(), lines(&self.indirect)),
            (self.candidates.len(), lines(&self.candidates)),
            (
                self.counted_handlers().count(),
                self.counted_handlers().map(OutsideHandler::line).collect(),
            ),
        ]
    }

    /// The vector handlers outside ISRAM that are counted.
    pub fn counted_handlers(&self) -> impl Iterator<Item = &OutsideHandler> {
        self.handlers
            .iter()
            .filter(|h| h.kind == HandlerKind::Counted)
    }
}

/// The most of each counted kind of [`HotExits`] an image may have. Once one limit is given, a
/// kind without one may have none; with no limit given nothing is checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits(pub [Option<u64>; 4]);

impl Limits {
    /// The budget keys; the `cargo rp1 check` options are the same words with `-`
    /// (`--hot-exits`, ...).
    pub const KEYS: [&'static str; 4] = [
        "hot_exits",
        "hot_indirect",
        "hot_candidates",
        "handlers_outside_isram",
    ];
    /// What each kind counts, for messages.
    pub const WHAT: [&'static str; 4] = [
        "hot exits (calls that leave ISRAM on every completed iteration of a loop in an ISRAM \
         function or every entry of an ISRAM handler that returns)",
        "hot indirect calls (indirect calls in those positions, callee unknown)",
        "hot exit candidates (calls that leave ISRAM on every iteration of an ISRAM loop through \
         a back edge, whose other back edges are taken before the call or only wait)",
        "vector handlers outside ISRAM (neither in the declared shared-SRAM region nor park \
         handlers)",
    ];

    /// The kind that a `cargo rp1 check` option limits.
    pub fn option(option: &str) -> Option<usize> {
        let key = option.strip_prefix("--")?.replace('-', "_");
        Self::KEYS.iter().position(|k| *k == key)
    }

    pub fn is_set(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    /// Each kind's (index, count, limit) when the limits are set.
    pub fn counts(&self, hot: &HotExits) -> Vec<(usize, usize, u64)> {
        if !self.is_set() {
            return Vec::new();
        }
        let kinds = hot.kinds();
        (0..4)
            .map(|i| (i, kinds[i].0, self.0[i].unwrap_or(0)))
            .collect()
    }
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

/// What an instruction does besides control flow, for the wait and park rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quiet {
    /// `wfe`, `wfi`, `nop`, `yield`, or an unconditional branch inside the function.
    Wait,
    /// `push`, or `mov` between registers: frame setup.
    Frame,
    Other,
}

impl Insn {
    /// The target of a direct call or tail call.
    fn direct_target(&self) -> Option<u32> {
        match *self {
            Insn::Call {
                target: Target::Address(a),
                ..
            }
            | Insn::Tail {
                target: Target::Address(a),
                ..
            } => Some(a),
            _ => None,
        }
    }
}

/// A function's instructions, decoded on their own: its first instruction is its only entry.
#[derive(Clone)]
struct Decoded {
    address: Vec<u32>,
    insns: Vec<Insn>,
    quiet: Vec<Quiet>,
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
        // No mapping symbols: this analysis reads unbounded tables itself (`table_by_extent`).
        let flows = flow_analysis(&part, &Mapping::new(), read_word);
        let n = part.instructions.len();
        let mut insns = Vec::with_capacity(n);
        let mut quiet = Vec::with_capacity(n);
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
            quiet.push(match step.op() {
                _ if conditional => Quiet::Other,
                "wfe" | "wfi" | "nop" | "yield" => Quiet::Wait,
                "b" if matches!(insn, Insn::Jump { falls: false, .. }) => Quiet::Wait,
                "push" => Quiet::Frame,
                "mov" if step.parts.iter().all(|p| reg(p).is_some()) => Quiet::Frame,
                _ => Quiet::Other,
            });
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
            quiet,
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

    /// The instructions the entry reaches; an instruction the analysis cannot decode ends its
    /// path.
    fn reachable(&self, returns: &dyn Fn(Target) -> bool) -> Vec<usize> {
        let mut seen = vec![false; self.insns.len()];
        let mut todo = vec![0];
        let mut out = Vec::new();
        while let Some(k) = todo.pop() {
            if std::mem::replace(&mut seen[k], true) {
                continue;
            }
            out.push(k);
            if let Ok((s, _)) = self.successors(k, returns) {
                todo.extend(s);
            }
        }
        out
    }

    /// The direct call and tail call targets of every instruction.
    fn calls(&self) -> impl Iterator<Item = u32> + '_ {
        self.insns.iter().filter_map(Insn::direct_target)
    }

    /// The direct call and tail call targets of the instructions the entry reaches.
    fn reachable_calls(&self, returns: &dyn Fn(Target) -> bool) -> Vec<u32> {
        self.reachable(returns)
            .into_iter()
            .filter_map(|k| self.insns[k].direct_target())
            .collect()
    }

    /// Whether the function is a park handler ([`HandlerKind::Park`]): every instruction the
    /// entry reaches sets up a frame or waits, and it neither returns nor stops.
    fn parks(&self, returns: &dyn Fn(Target) -> bool) -> bool {
        self.reachable(returns).into_iter().all(|k| {
            self.quiet[k] != Quiet::Other
                && matches!(self.successors(k, returns), Ok((s, false)) if !s.is_empty())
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
    /// Reachable instructions where an invocation may stop without returning: traps and calls
    /// or tail calls that cannot return, and the conditional ones, which stop on their taken
    /// edge.
    stops: Vec<usize>,
    /// What [`Cfg::every_invocation`] judges a call against: the returns, or, when the
    /// function cannot return, the stops and the heads of loops from which no stop can be
    /// reached.
    ends: Vec<usize>,
    /// Reachable calls and tail calls.
    sites: Vec<Site>,
    address: Vec<u32>,
    quiet: Vec<Quiet>,
    /// Immediate dominator of each reachable instruction (the entry is its own).
    idom: Vec<Option<usize>>,
    pred: Vec<Vec<usize>>,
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
            stops: Vec::new(),
            ends: Vec::new(),
            sites: Vec::new(),
            address: decoded.address.clone(),
            quiet: decoded.quiet.clone(),
            idom: Vec::new(),
            pred: Vec::new(),
            loops: BTreeMap::new(),
        };
        let mut seen = vec![false; n];
        let mut todo = vec![0];
        while let Some(k) = todo.pop() {
            if std::mem::replace(&mut seen[k], true) {
                continue;
            }
            let (mut succ, exit) = decoded.successors(k, returns)?;
            let stops_when_taken = match decoded.insns[k] {
                Insn::Trap { falls } => falls,
                Insn::Call {
                    target,
                    conditional,
                } => conditional && !returns(target),
                Insn::Tail { target, falls } => falls && !returns(target),
                _ => false,
            };
            if exit {
                cfg.exits.push(k);
            } else if succ.is_empty() || stops_when_taken {
                cfg.stops.push(k);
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
                _ => {}
            }
            succ.sort_unstable();
            succ.dedup();
            todo.extend(&succ);
            cfg.succ[k] = succ;
        }
        cfg.exits.sort_unstable();
        cfg.stops.sort_unstable();
        cfg.sites.sort_by_key(|s| s.at);
        cfg.dominators();
        cfg.pred = cfg.predecessors();
        cfg.find_loops()?;
        cfg.ends = if cfg.exits.is_empty() {
            // Loops from which no stop can be reached never end; an entry that reaches one
            // passes its head.
            let mut finish = vec![false; n];
            let mut todo = cfg.stops.clone();
            while let Some(k) = todo.pop() {
                if !std::mem::replace(&mut finish[k], true) {
                    todo.extend(&cfg.pred[k]);
                }
            }
            let closed = cfg.loops.keys().filter(|&&h| !finish[h]);
            let mut ends: Vec<usize> = cfg.stops.iter().chain(closed).copied().collect();
            ends.sort_unstable();
            ends
        } else {
            cfg.exits.clone()
        };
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
        let pred = &self.pred;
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

    /// Whether `site` runs on every invocation that returns to the caller: it dominates every
    /// return. Paths that end abnormally do not count. When the function cannot return, it
    /// must run on every path to where an invocation stops instead ([`Cfg::ends`]). A
    /// conditional tail call runs only on its taken edge, which ends the invocation: it runs
    /// every time when that edge is the only end.
    fn every_invocation(&self, site: &Site) -> bool {
        if site.conditional {
            return site.tail && self.ends == [site.at];
        }
        !self.ends.is_empty() && self.ends.iter().all(|&e| self.dominates(site.at, e))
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

    /// A candidate loop of `k`: (head, latch) of a loop where `k` dominates a latch and every
    /// other latch either dominates `k` (its back edge is taken before `k` is reached) or ends
    /// a retry arm ([`Cfg::retry_arm`]). Every iteration through that latch runs `k`; whether
    /// the other back edges wait for an event or count is not known. Checked after
    /// [`Cfg::hot_loop`].
    fn candidate(&self, k: usize) -> Option<(u32, u32)> {
        self.loops.iter().find_map(|(&h, (latches, body))| {
            let through = latches.iter().find(|&&l| self.dominates(k, l))?;
            let others_wait = latches
                .iter()
                .all(|&l| self.dominates(k, l) || self.dominates(l, k) || self.retry_arm(l, k));
            (body.contains(&k) && others_wait).then(|| (self.address[h], self.address[*through]))
        })
    }

    /// Whether latch `l` ends a retry arm before `k`: a chain of instructions that only wait
    /// ([`Quiet::Wait`]), each with one predecessor, from a branch that dominates `k`.
    fn retry_arm(&self, l: usize, k: usize) -> bool {
        let mut n = l;
        loop {
            if self.quiet[n] != Quiet::Wait {
                return false;
            }
            match self.pred[n].as_slice() {
                [p] if self.dominates(*p, k) => return true,
                [p] if *p != l => n = *p,
                _ => return false,
            }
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
type Calls = Vec<(u32, Option<String>)>;

/// What a function contributes to the result, compared across the readings of its open table
/// bytes.
#[derive(PartialEq)]
struct Summary {
    sites: Vec<SiteSummary>,
    loops: bool,
    returns: bool,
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
    /// The candidate loop and latch.
    candidate: Option<(u32, u32)>,
    every_invocation: bool,
}

impl Summary {
    fn new(cfg: &Cfg, returns: bool) -> Self {
        Self {
            sites: cfg
                .sites
                .iter()
                .map(|s| SiteSummary {
                    address: s.address,
                    target: s.target,
                    conditional: s.conditional,
                    tail: s.tail,
                    hot_loop: cfg.hot_loop(s.at),
                    candidate: cfg.candidate(s.at),
                    every_invocation: cfg.every_invocation(s),
                })
                .collect(),
            loops: !cfg.loops.is_empty(),
            returns,
        }
    }
}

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

    /// The calls leaving ISRAM that the ISRAM function at `address` makes on every invocation
    /// ([`Cfg::every_invocation`]), through its ISRAM callees. Recursion is refused before
    /// ([`Image::refuse_cycles`]), so the descent ends.
    fn every(&self, address: u32, memo: &mut BTreeMap<u32, Calls>) -> Result<Calls> {
        if let Some(done) = memo.get(&address) {
            return Ok(done.clone());
        }
        let (name, cfg) = &self.cfgs[&address];
        let mut out = Vec::new();
        for site in &cfg.sites {
            if !cfg.every_invocation(site) {
                continue;
            }
            match self.resolve(name, site)? {
                Callee::Outside(a) => out.push((site.address, Some(self.name(a)))),
                Callee::Indirect => out.push((site.address, None)),
                Callee::Isram(g) => out.extend(self.every(g, memo)?),
            }
        }
        memo.insert(address, out.clone());
        Ok(out)
    }

    /// Refuses recursion through an ISRAM function: a cycle of direct calls and tail calls that
    /// passes through one. Each turn of it is a loop that no function's own graph contains.
    /// The calls of every function are those its entry reaches, in any reading of its open
    /// table bytes (`readings`; every instruction when there are too many readings to try).
    fn refuse_cycles(
        &self,
        decoded: &BTreeMap<u32, Decoded>,
        readings: &BTreeMap<u32, Option<Vec<Decoded>>>,
        returns: &dyn Fn(Target) -> bool,
    ) -> Result<()> {
        let through_thunk = |a: u32| self.thunks.get(&a).copied().unwrap_or(a);
        let mut edges: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for (&address, d) in decoded {
            let targets: Vec<u32> = match &readings[&address] {
                Some(readings) => readings
                    .iter()
                    .flat_map(|d| d.reachable_calls(returns))
                    .collect(),
                None => d.calls().collect(),
            };
            edges.insert(address, targets.into_iter().map(through_thunk).collect());
        }
        for (&start, (name, _)) in &self.cfgs {
            // Breadth first from `start`'s callees back to `start`; `from` records the path.
            let mut from: BTreeMap<u32, u32> = BTreeMap::new();
            let mut todo = std::collections::VecDeque::from([start]);
            while let Some(f) = todo.pop_front() {
                for &g in edges.get(&f).into_iter().flatten() {
                    if g == start {
                        // `f` back to `start`, which has no entry in `from`.
                        let mut cycle = vec![f];
                        while let Some(&p) = from.get(cycle.last().unwrap()) {
                            cycle.push(p);
                        }
                        cycle.reverse();
                        cycle.push(start);
                        let cycle: Vec<String> =
                            cycle.iter().map(|&f| demangle(&self.name(f))).collect();
                        return Err(refuse(
                            name,
                            format!("calls form a cycle through ISRAM: {}", cycle.join(" -> ")),
                        ));
                    }
                    if g != start && !from.contains_key(&g) {
                        from.insert(g, f);
                        todo.push_back(g);
                    }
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
/// image with a size). `declared` is the declared shared-SRAM region (`__scold..__ecold`);
/// `handlers` are the vector table entries with a description each; `mapping` the mapping
/// symbols; `read_word` reads immutable image words (switch tables).
pub(crate) fn analyse(
    program: &Program,
    functions: &[Function],
    isram: Range<u32>,
    declared: Range<u32>,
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
    for (address, others) in &readings {
        let (name, cfg) = &image.cfgs[address];
        let first = Summary::new(cfg, returning.contains(address));
        if others
            .iter()
            .any(|(other, returns)| Summary::new(other, *returns) != first)
        {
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
    image.refuse_cycles(&decoded, &variants, &returns)?;
    let mut memo = BTreeMap::new();
    let mut found: BTreeMap<(String, Option<String>, u32), HotExit> = BTreeMap::new();
    for (&address, (name, cfg)) in &image.cfgs {
        let handler = handlers.contains_key(&address);
        if cfg.loops.is_empty() && !handler {
            continue;
        }
        for site in &cfg.sites {
            let hot_loop = (!site.conditional).then(|| cfg.hot_loop(site.at)).flatten();
            let candidate = (!site.conditional)
                .then(|| cfg.candidate(site.at))
                .flatten();
            let context = if let Some(head) = hot_loop {
                Context::Loop(head)
            } else if handler && cfg.every_invocation(site) {
                if cfg.exits.is_empty() {
                    Context::HandlerStops
                } else {
                    Context::Handler
                }
            } else if let Some((head, latch)) = candidate {
                Context::Candidate { head, latch }
            } else {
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
                let exit = HotExit {
                    function: name.to_string(),
                    via: via.clone(),
                    site,
                    callee,
                    context,
                };
                // One entry per (function, via, site); a hot exit wins over a candidate.
                let entry = found
                    .entry((name.to_string(), via, site))
                    .or_insert(exit.clone());
                if matches!(entry.context, Context::Candidate { .. })
                    && !matches!(context, Context::Candidate { .. })
                {
                    *entry = exit;
                }
            }
        }
    }
    let (candidates, first): (Vec<_>, Vec<_>) = found
        .into_values()
        .partition(|e| matches!(e.context, Context::Candidate { .. }));
    let (indirect, direct) = first.into_iter().partition(|e| e.callee.is_none());
    let handlers = handlers
        .iter()
        .filter(|(a, _)| !isram.contains(*a))
        .map(|(&address, vector)| OutsideHandler {
            function: image.name(address),
            address,
            vector: vector.clone(),
            kind: if declared.contains(&address) {
                HandlerKind::Declared
            } else if decoded.get(&address).is_some_and(|d| d.parks(&returns)) {
                HandlerKind::Park
            } else {
                HandlerKind::Counted
            },
        })
        .collect();
    Ok(HotExits {
        direct,
        indirect,
        candidates,
        handlers,
    })
}

#[cfg(test)]
mod tests;
