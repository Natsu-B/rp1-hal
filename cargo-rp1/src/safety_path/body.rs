//! The rules for the instructions of one reached function (rules 3 to 5 of [`super`]).
//!
//! Each rule recognises the shape the compiler gives the gate and refuses any other: there is
//! no analysis of values or paths, so a refusal does not mean that the code is wrong.
use super::{Data, Function};
use crate::mnemonic;
use std::collections::{BTreeMap, BTreeSet};

const SP: u16 = 1 << 13;
const LR: u16 = 1 << 14;
const PC: u16 = 1 << 15;

/// One line of the listing: an instruction, or a data directive (`base` starts with `.`).
pub(super) struct Line<'a> {
    pub at: u32,
    pub op: &'a str,
    /// The operands, without the symbol objdump prints after a target.
    pub args: &'a str,
    /// The mnemonic without condition and width.
    base: &'a str,
    condition: Option<&'a str>,
    /// The registers it names, a list expanded.
    names: u16,
    stack: Stack,
}

/// What an instruction does to sp.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stack {
    Keeps,
    /// Moves it down by this many bytes, saving these registers there.
    Lowers(u32, u16),
    /// Moves it up by this many bytes, restoring these registers from there.
    Raises(u32, u16),
    Unknown,
}

/// The register an operand is, and nothing else.
fn register(operand: &str) -> Option<u16> {
    crate::reg(operand).map(|r| 1 << r)
}

/// The registers of `{...}` at the end of the operands; `None` if a part is no register.
fn list(args: &str) -> Option<u16> {
    let (_, list) = args.split_once('{')?;
    let mut mask = 0;
    for part in list.strip_suffix('}')?.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (crate::reg(first)?, crate::reg(last)?);
        mask |= (first..=last).fold(0, |mask, r| mask | 1 << r);
    }
    Some(mask)
}

/// The number of `#n`.
fn number(operand: &str) -> Option<u32> {
    operand.trim().strip_prefix('#')?.parse().ok()
}

impl<'a> Line<'a> {
    pub fn new(at: u32, op: &'a str, args: &'a str) -> Self {
        let m = mnemonic::decode(op);
        let base = if op.starts_with('.') { op } else { m.base };
        let args = args.split('<').next().unwrap_or("").trim();
        let names = args
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter_map(register)
            .fold(list(args).unwrap_or(0), |mask, r| mask | r);
        Self {
            at,
            op,
            args,
            base,
            condition: m.condition,
            names,
            stack: stack(base, args),
        }
    }

    pub fn is_instruction(&self) -> bool {
        mnemonic::is_known(self.op)
    }

    /// `b`, `bl`, `cbz`, `cbnz` and `blx` to an address.
    pub fn is_direct(&self) -> bool {
        match self.base {
            "cbz" | "cbnz" => true,
            "b" | "bl" | "blx" => first(self.args).and_then(register).is_none(),
            _ => false,
        }
    }

    fn is_table(&self) -> bool {
        matches!(self.base, "tbb" | "tbh")
    }

    /// Whether it loads pc from the stack.
    fn pops_pc(&self) -> bool {
        matches!(self.stack, Stack::Raises(_, restored) if restored & PC != 0)
    }

    /// A branch through a register or another write of pc (table branches and loads from the
    /// stack aside).
    fn is_indirect(&self) -> bool {
        let first = first(self.args).and_then(register);
        match self.base {
            "bx" => first != Some(LR),
            "blx" => first.is_some(),
            _ if self.stack != Stack::Keeps => false,
            "ldm" | "ldmia" | "ldmdb" | "ldmfd" | "ldmea" => self.names & PC != 0,
            "cmp" | "cmn" | "tst" | "teq" => false,
            base if base.starts_with("st") => false,
            _ => first == Some(PC),
        }
    }

    /// Whether control may leave the straight line here, calls included.
    fn transfers(&self) -> bool {
        self.is_table()
            || matches!(self.base, "b" | "bl" | "blx" | "bx" | "cbz" | "cbnz")
            || self.pops_pc()
            || self.is_indirect()
    }

    /// Whether control never reaches the next line.
    fn ends(&self) -> bool {
        self.condition.is_none()
            && (self.is_table() || matches!(self.base, "b" | "bx" | "udf") || self.pops_pc())
    }

    /// The offset and size of what a load or store reaches from the register `base`; `None` if
    /// it uses another base or an index register.
    fn access(&self, base: u16) -> Option<(i32, u32)> {
        if !self.base.starts_with("ld") && !self.base.starts_with("st") {
            return None;
        }
        if self.base.starts_with("ldm") || self.base.starts_with("stm") {
            let (from, _) = self.args.split_once(',')?;
            let bytes = 4 * list(self.args)?.count_ones();
            let below = matches!(self.base, "ldmdb" | "ldmea" | "stmdb" | "stmfd");
            let offset = if below { -(bytes as i32) } else { 0 };
            return (register(from.trim_end_matches('!'))? == base).then_some((offset, bytes));
        }
        let (_, address) = self.args.split_once('[')?;
        let (address, _) = address.split_once(']')?;
        let (from, offset) = match address.split_once(',') {
            Some((from, offset)) => (from, offset.trim().strip_prefix('#')?.parse().ok()?),
            None => (address, 0),
        };
        let bytes = match self.base {
            "ldrb" | "ldrbt" | "ldrsb" | "ldrsbt" | "ldrexb" | "strb" | "strbt" | "strexb" => 1,
            "ldrh" | "ldrht" | "ldrsh" | "ldrsht" | "ldrexh" | "strh" | "strht" | "strexh" => 2,
            "ldrd" | "ldrexd" | "strd" | "strexd" => 8,
            _ => 4,
        };
        (register(from)? == base).then_some((offset, bytes))
    }

    /// The registers it writes. A call writes those the callee need not keep.
    fn writes(&self) -> u16 {
        const CALL: u16 = 0b1111 | 1 << 12 | LR;
        let mut operands = self.args.split(',').map(|r| register(r).unwrap_or(0));
        let mut next = || operands.next().unwrap_or(0);
        let written = match self.base {
            "bl" | "blx" => return CALL,
            "cmp" | "cmn" | "tst" | "teq" | "cbz" | "cbnz" | "bx" | "push" => return 0,
            "pop" => return list(self.args).unwrap_or(0),
            "ldrd" | "ldrexd" | "smlal" | "smull" | "umlal" | "umull" => next() | next(),
            base if base.starts_with("ldm") => list(self.args).unwrap_or(0),
            base if base.starts_with("st") && !base.starts_with("strex") => 0,
            _ => next(),
        };
        let written_back = match self.args.split_once('[') {
            Some((_, address)) => address
                .split_once(']')
                .filter(|(_, rest)| rest.starts_with(['!', ',']))
                .and_then(|(address, _)| first(address).and_then(register)),
            None => self
                .args
                .split_once("!,")
                .and_then(|(from, _)| register(from)),
        };
        written | written_back.unwrap_or(0)
    }

    /// The register and value of a move of an immediate.
    fn immediate(&self) -> Option<(u16, u32)> {
        let (to, value) = self.args.split_once(',')?;
        matches!(self.base, "mov" | "movs" | "movw" | "movt")
            .then_some((register(to)?, number(value)?))
    }

    fn text(&self) -> String {
        format!("{} {}", self.op, self.args).trim_end().to_string()
    }
}

fn first(args: &str) -> Option<&str> {
    args.split(',').next()
}

fn stack(base: &str, args: &str) -> Stack {
    let parts: Vec<&str> = args.split(',').map(str::trim).collect();
    let listed = match base {
        "push" | "pop" => Some(args),
        _ => args.strip_prefix("sp!,"),
    };
    if let Some(registers) = listed {
        return match (base, list(registers)) {
            ("push" | "stmdb" | "stmfd", Some(r)) => Stack::Lowers(4 * r.count_ones(), r),
            ("pop" | "ldm" | "ldmia" | "ldmfd", Some(r)) => Stack::Raises(4 * r.count_ones(), r),
            _ => Stack::Unknown,
        };
    }
    match (base, &parts[..]) {
        ("str", [r, "[sp", "#-4]!"]) => {
            return register(r).map_or(Stack::Unknown, |r| Stack::Lowers(4, r));
        }
        ("ldr", [r, "[sp]", "#4"]) => {
            return register(r).map_or(Stack::Unknown, |r| Stack::Raises(4, r));
        }
        ("sub" | "subw", ["sp", n] | ["sp", "sp", n]) => {
            return number(n).map_or(Stack::Unknown, |n| Stack::Lowers(n, 0));
        }
        ("add" | "addw", ["sp", n] | ["sp", "sp", n]) => {
            return number(n).map_or(Stack::Unknown, |n| Stack::Raises(n, 0));
        }
        _ => {}
    }
    let reads = matches!(base, "cmp" | "cmn" | "tst" | "teq") || base.starts_with("st");
    let written_back = args
        .split_once("[sp")
        .and_then(|(_, rest)| rest.split_once(']'))
        .is_some_and(|(_, rest)| rest.starts_with(['!', ',']));
    if first(args).and_then(register) == Some(SP) && !reads
        || written_back
        || base == "msr"
            && ["SP", "CONTROL"]
                .iter()
                .any(|r| args.to_ascii_uppercase().contains(r))
    {
        return Stack::Unknown;
    }
    Stack::Keeps
}

/// A failure: the address and what is wrong there.
type Error = (u32, String);

/// Checks one function, not a thunk. `body` holds the lines of `function` in order.
pub(super) fn check(data: &Data<'_>, function: &Function, body: &[Line<'_>]) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut starts = BTreeSet::new();
    for line in body {
        if line.is_instruction() {
            starts.insert(line.at);
        } else if !matches!(line.op, ".word" | ".short" | ".byte") {
            errors.push((line.at, format!("{} cannot be read", line.text())));
        }
        let unread = line.args.contains([';', '^'])
            || line.args.contains('{') && list(line.args).is_none()
            || matches!(line.base, "mov" | "movs" | "movw" | "movt")
                && line.args.contains(", #")
                && line.immediate().is_none();
        if unread {
            errors.push((line.at, format!("{} cannot be read", line.text())));
        }
    }
    let mut targets: BTreeSet<u32> = body
        .iter()
        .filter(|line| line.is_direct())
        .filter_map(|line| super::target(line.args))
        .collect();
    let mut table_data = BTreeSet::new();
    for (n, line) in body.iter().enumerate().filter(|(_, line)| line.is_table()) {
        let Some(found) = table_targets(&body[n..]) else {
            errors.push((
                line.at,
                format!(
                    "branch table of {} cannot be read after the instruction",
                    line.text()
                ),
            ));
            continue;
        };
        for target in found {
            targets.insert(target);
            if !starts.contains(&target) {
                errors.push((
                    line.at,
                    format!(
                        "branch table of {} to 0x{target:08x}, which is no instruction of the function",
                        line.op
                    ),
                ));
            }
        }
        let entries = body[n + 1..].iter().take_while(|l| l.op.starts_with('.'));
        table_data.extend(entries.map(|l| l.at));
    }
    errors.extend(flow_errors(function, body, &starts, &targets));
    errors.extend(frame_errors(function, body, &targets));
    errors.extend(data_errors(data, body, &targets, &table_data));
    errors
}

/// Rule 3 without the returns: no indirect branch, and control runs into instructions only.
fn flow_errors(
    function: &Function,
    body: &[Line<'_>],
    starts: &BTreeSet<u32>,
    targets: &BTreeSet<u32>,
) -> Vec<Error> {
    let mut errors = Vec::new();
    if body.first().map(|line| line.at) != Some(function.start) {
        errors.push((function.start, "has no instruction at its start".into()));
    }
    let mut falls = true;
    for (n, line) in body.iter().enumerate() {
        if line.is_indirect() {
            errors.push((line.at, format!("indirect branch {}", line.text())));
        }
        if matches!(line.base, "svc" | "bkpt" | "udf") {
            errors.push((line.at, format!("{} raises an exception", line.text())));
        }
        if let Some(target) = super::target(line.args).filter(|_| line.is_direct())
            && (function.start..function.end).contains(&target)
            && !starts.contains(&target)
        {
            errors.push((
                line.at,
                format!(
                    "{} to 0x{target:08x}, which is no instruction of the function",
                    line.op
                ),
            ));
        }
        if !starts.contains(&line.at) {
            continue;
        }
        // Alignment after an unconditional exit is not run.
        falls = (falls || targets.contains(&line.at)) && !line.ends();
        let next = body.get(n + 1).map_or(function.end, |line| line.at);
        if falls && !starts.contains(&next) {
            errors.push((
                line.at,
                format!(
                    "{} runs into 0x{next:08x}, which is no instruction of the function",
                    line.text()
                ),
            ));
        }
    }
    errors
}

/// Rule 3, the returns: the function returns, and tail calls, with the lr it was entered with.
/// It may leave lr and sp alone. Otherwise every change of sp is in the [`prologue`] or undoes
/// it before an exit ([`exits`]). In every function the [`stores`] through sp stay in the frame.
fn frame_errors(function: &Function, body: &[Line<'_>], targets: &BTreeSet<u32>) -> Vec<Error> {
    let unknown: Vec<Error> = body
        .iter()
        .filter(|line| line.stack == Stack::Unknown)
        .map(|line| {
            let why = format!("{} changes sp in an unknown way", line.text());
            (line.at, why)
        })
        .collect();
    if !unknown.is_empty() {
        return unknown;
    }
    let frame = match prologue(body, targets) {
        Ok(frame) => frame,
        Err(error) => return vec![error],
    };
    let mut errors = stores(body, &frame);
    errors.extend(exits(function, body, targets, &frame));
    errors
}

/// What the prologue leaves on the stack.
struct Frame {
    size: u32,
    /// Whether the top word of the frame is the saved lr.
    saves_lr: bool,
    /// The number of lines up to the end of the prologue.
    lines: usize,
}

/// Whether an instruction names memory at sp.
fn on_stack(line: &Line<'_>) -> bool {
    line.args.contains("[sp") || line.args.starts_with("sp,")
}

/// The frame: every instruction that lowers sp comes before any branch, call, branch target or
/// conditional instruction, and only the first one saves lr. No other instruction up to the
/// last one uses lr or the stack or raises sp: the saved lr would lie below sp, where an
/// exception overwrites it.
fn prologue(body: &[Line<'_>], targets: &BTreeSet<u32>) -> Result<Frame, Error> {
    let lowers: Vec<(usize, u32, u16)> = body
        .iter()
        .enumerate()
        .filter_map(|(n, line)| match line.stack {
            Stack::Lowers(bytes, saved) => Some((n, bytes, saved)),
            _ => None,
        })
        .collect();
    let (Some(&(first, _, saved)), Some(&(last, ..))) = (lowers.first(), lowers.last()) else {
        return Ok(Frame {
            size: 0,
            saves_lr: false,
            lines: 0,
        });
    };
    let shape = body[..=last].iter().enumerate().all(|(n, line)| {
        let lowers = matches!(line.stack, Stack::Lowers(..));
        !targets.contains(&line.at)
            && !line.transfers()
            && line.condition.is_none()
            && (n == first || line.names & LR == 0)
            && (lowers || line.stack == Stack::Keeps && !on_stack(line))
    });
    if !shape || lowers.iter().any(|&(.., saved)| saved & PC != 0) {
        let why = format!(
            "{} lowers sp outside a prologue that saves lr first",
            body[last].text()
        );
        return Err((body[last].at, why));
    }
    Ok(Frame {
        size: lowers.iter().map(|&(_, bytes, _)| bytes).sum(),
        saves_lr: saved & LR != 0,
        lines: last + 1,
    })
}

/// A store through sp stays in the function's frame, below the saved lr: above the frame are
/// the caller's, and in a handler the exception's return address. Stores through other
/// registers are not followed.
fn stores(body: &[Line<'_>], frame: &Frame) -> Vec<Error> {
    let end = frame.size - if frame.saves_lr { 4 } else { 0 };
    body[frame.lines..]
        .iter()
        .filter(|line| line.base.starts_with("st") && on_stack(line))
        .filter(|line| store_offset(line).is_none_or(|bytes| bytes.end > end))
        .map(|line| {
            let why = format!(
                "{} may overwrite the saved lr or the caller's stack",
                line.text()
            );
            (line.at, why)
        })
        .collect()
}

/// Before each exit the instructions that raise sp, in one straight line, undo the whole frame,
/// and the last one loads pc (the exit) or lr (directly before it). Nothing else raises sp.
fn exits(
    function: &Function,
    body: &[Line<'_>],
    targets: &BTreeSet<u32>,
    frame: &Frame,
) -> Vec<Error> {
    let mut errors = Vec::new();
    let touches_lr = body
        .iter()
        .any(|line| matches!(line.base, "bl" | "blx") || line.names & LR != 0 && line.base != "bx");
    let mut undone_by_exit = BTreeSet::new();
    for (n, line) in body.iter().enumerate() {
        let pops = line.pops_pc();
        let leaves = line.is_direct()
            && !matches!(line.base, "bl" | "blx")
            && super::target(line.args)
                .is_some_and(|t| !(function.start..function.end).contains(&t));
        let returns = line.base == "bx" && line.names == LR;
        if !(pops || leaves || returns) {
            continue;
        }
        let (mut undone, mut restored) = (0, 0);
        let mut k = if pops { n + 1 } else { n };
        let mut straight = pops || !targets.contains(&line.at);
        while undone < frame.size && straight && k > 0 {
            k -= 1;
            let before = &body[k];
            if let Stack::Raises(bytes, registers) = before.stack {
                if k != n && (before.condition.is_some() || line.condition.is_some()) {
                    break;
                }
                undone += bytes;
                if k == n || k + 1 == n {
                    restored |= registers;
                }
                undone_by_exit.insert(k);
            }
            if k != n && (before.transfers() || before.stack == Stack::Keeps && on_stack(before)) {
                break;
            }
            straight = !targets.contains(&before.at);
        }
        let lr = if pops { PC } else { LR };
        let returns_lr = frame.saves_lr && restored & lr != 0 || !pops && !touches_lr;
        if undone != frame.size || !returns_lr {
            let why = format!(
                "{} leaves without restoring the saved lr and sp",
                line.text()
            );
            errors.push((line.at, why));
        }
    }
    for (n, line) in body.iter().enumerate() {
        if matches!(line.stack, Stack::Raises(..)) && !undone_by_exit.contains(&n) {
            let why = format!("{} raises sp away from an exit", line.text());
            errors.push((line.at, why));
        }
    }
    errors
}

/// The bytes above sp that a store to `[sp]` or `[sp, #n]` writes.
fn store_offset(line: &Line<'_>) -> Option<std::ops::Range<u32>> {
    let (_, offset) = line.args.split_once("[sp")?;
    let offset = match offset.strip_suffix(']')? {
        "" => 0,
        offset => number(offset.strip_prefix(',')?)?,
    };
    let bytes = match line.base {
        "strb" => 1,
        "strh" => 2,
        "strd" | "strexd" => 8,
        _ => 4,
    };
    Some(offset..offset + bytes)
}

/// Rule 5: the addresses the function builds, what it accesses at an offset from them, and its
/// literal loads.
fn data_errors(
    data: &Data<'_>,
    body: &[Line<'_>],
    targets: &BTreeSet<u32>,
    table_data: &BTreeSet<u32>,
) -> Vec<Error> {
    let literals: BTreeMap<u32, Option<u32>> = body
        .iter()
        .filter(|line| line.op == ".word" && !table_data.contains(&line.at))
        .map(|line| {
            let value = line.args.strip_prefix("0x");
            (line.at, value.and_then(|v| u32::from_str_radix(v, 16).ok()))
        })
        .collect();
    let index: BTreeMap<u32, usize> = body.iter().enumerate().map(|(n, l)| (l.at, n)).collect();
    let mut errors = Vec::new();
    for (n, line) in body.iter().enumerate() {
        let unknown = (
            line.at,
            format!(
                "{}: an image address without a movw directly on the way to it",
                line.text()
            ),
        );
        let (register, built) = if let Some(&value) = literals.get(&line.at) {
            let Some(value) = value else {
                errors.push((line.at, format!("{} cannot be read", line.text())));
                continue;
            };
            (None, value)
        } else if line.base == "movt" {
            let Some((to, high)) = line.immediate() else {
                errors.push(unknown);
                continue;
            };
            let Some(low) = low_half(&body[..=n], to, targets) else {
                if data.has_high_half(high) {
                    errors.push(unknown);
                }
                continue;
            };
            (Some(to), high << 16 | low)
        } else if let Some((to, value)) = line.immediate() {
            (Some(to), value)
        } else {
            let uses_pc = line.names & PC != 0 || line.base == "adr";
            if uses_pc && !line.is_table() && !line.pops_pc() && !line.is_indirect() {
                let literal = literal_address(line).and_then(|at| literals.get(&at));
                if let Some(&value) = literal {
                    // The address itself is checked at the word.
                    if let (Some(to), Some(value)) = (first(line.args).and_then(register), value)
                        && data.foreign(value).is_none()
                    {
                        errors.extend(access_errors(data, body, &index, n, to, value));
                    }
                } else {
                    errors.push((
                        line.at,
                        format!(
                            "{} reads pc other than to load a literal of the function",
                            line.text()
                        ),
                    ));
                }
            }
            continue;
        };
        if let Some(why) = data.foreign(built) {
            errors.push((line.at, format!("addresses 0x{built:08x} {why}")));
        } else if let Some(register) = register {
            errors.extend(access_errors(data, body, &index, n, register, built));
        }
    }
    errors
}

/// Rule 5 for the loads and stores through `register`, on every way from line `n`, which leaves
/// `address` in it, up to the next write of the register: each byte they reach.
fn access_errors(
    data: &Data<'_>,
    body: &[Line<'_>],
    index: &BTreeMap<u32, usize>,
    n: usize,
    register: u16,
    address: u32,
) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut seen = BTreeSet::new();
    let mut todo = following(body, index, n);
    while let Some(n) = todo.pop() {
        let line = &body[n];
        if !line.is_instruction() || !seen.insert(n) {
            continue;
        }
        if let Some((offset, bytes)) = line.access(register) {
            let start = address.wrapping_add_signed(offset);
            let foreign = (0..bytes).find_map(|byte| {
                let at = start.wrapping_add(byte);
                data.foreign(at).map(|why| (at, why))
            });
            if let Some((at, why)) = foreign {
                errors.push((line.at, format!("addresses 0x{at:08x} {why}")));
            }
        }
        if line.condition.is_some() || line.writes() & register == 0 {
            todo.extend(following(body, index, n));
        }
    }
    errors
}

/// The lines control may run into after line `n`, calls taken to return.
fn following(body: &[Line<'_>], index: &BTreeMap<u32, usize>, n: usize) -> Vec<usize> {
    let line = &body[n];
    let ways = if line.is_table() {
        table_targets(&body[n..]).unwrap_or_default()
    } else if line.is_direct() && !matches!(line.base, "bl" | "blx") {
        super::target(line.args).into_iter().collect()
    } else {
        Vec::new()
    };
    ways.iter()
        .filter_map(|at| index.get(at).copied())
        .chain((!line.ends() && n + 1 < body.len()).then_some(n + 1))
        .collect()
}

/// The low half under the `movt` of register `to` that ends `lines`: the nearest line before it
/// that names the register is a move of an immediate with the same condition, with no call,
/// branch or branch target in between (directly before, if conditional).
fn low_half(lines: &[Line<'_>], to: u16, targets: &BTreeSet<u32>) -> Option<u32> {
    let (movt, before) = lines.split_last()?;
    let mut below = movt.at;
    for line in before.iter().rev() {
        if targets.contains(&below) {
            return None;
        }
        if line.names & to != 0 {
            let (_, value) = line.immediate()?;
            return (line.base != "movt" && line.condition == movt.condition)
                .then_some(value & 0xffff);
        }
        if line.transfers() || movt.condition.is_some() {
            return None;
        }
        below = line.at;
    }
    None
}

/// The address `ldr rN, [pc, #n]` loads from.
fn literal_address(line: &Line<'_>) -> Option<u32> {
    let (_, offset) = line.args.split_once(", [pc")?;
    let offset: i32 = match offset.strip_suffix(']')? {
        "" => 0,
        offset => offset.strip_prefix(", #")?.parse().ok()?,
    };
    (line.base == "ldr")
        .then(|| ((line.at + 4) & !3).checked_add_signed(offset))
        .flatten()
}

/// The targets of the table branch at the start of `body`, from the data directives after it.
/// The alignment byte after an odd number of `tbb` entries counts as an entry: the listing
/// does not tell them apart.
fn table_targets(body: &[Line<'_>]) -> Option<Vec<u32>> {
    let (branch, rest) = body.split_first()?;
    if !branch.args.starts_with("[pc,") {
        return None;
    }
    let table = branch.at + 4;
    let mut data = Vec::new();
    for line in rest.iter().take_while(|line| line.op.starts_with('.')) {
        let size = match line.op {
            ".word" => 4,
            ".short" => 2,
            ".byte" => 1,
            _ => return None,
        };
        if line.at != table + data.len() as u32 {
            return None;
        }
        for value in line.args.split(',') {
            let value = u32::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()?;
            data.extend_from_slice(&value.to_le_bytes()[..size]);
        }
    }
    let width = if branch.base == "tbb" { 1 } else { 2 };
    if data.is_empty() || data.len() % width != 0 {
        return None;
    }
    let entry = |e: &[u8]| e.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
    Some(data.chunks(width).map(|e| table + 2 * entry(e)).collect())
}
