//! What one trial does, computed from the boot seed, its slot and its number. `verify.py`
//! computes the same from the log, so every random draw here has its counterpart there.
//!
//! Only the subset `bar2-keep` exists: the old owner dies (Q1) or unlocks (Q2) with stores to
//! link SRAM behind it, and the successor stores nothing.
use crate::observer::{mix, payload};

pub const DIRTY: u32 = 1;
pub const CLEAN: u32 = 2;

/// Places: the owner word, 15 lanes as low and high half, the block's sequence and payload.
pub const OWNER: usize = 0;
pub const LANES: usize = 15;
pub const SEQ: usize = 1 + 2 * LANES;
pub const PLACES: usize = SEQ + 9;
pub const fn lane(lane: usize, high: usize) -> usize {
    1 + 2 * lane + high
}
pub type Memory = [u32; PLACES];

#[derive(Clone, Debug)]
pub struct Rng(u64);
impl Rng {
    pub fn of(seed: u64, stream: u32, index: u32) -> Self {
        Self(seed ^ Self(u64::from(stream) << 32 | u64::from(index)).next())
    }
    /// SplitMix64.
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u32) -> u32 {
        (((self.next() >> 32) * u64::from(n)) >> 32) as u32
    }
    pub fn coin(&mut self) -> bool {
        self.below(2) == 1
    }
    pub fn shuffled(&mut self, n: usize) -> Vec<u16> {
        let mut all: Vec<u16> = (0..n as u16).collect();
        for i in (1..n).rev() {
            all.swap(i, self.below(i as u32 + 1) as usize);
        }
        all
    }
}
/// Streams of [`Rng::of`].
const TRIAL: u32 = 1;
const UNIT: u32 = 2;
const CPUS: u32 = 3;
/// S's read orders. They change no expected value, and `verify.py` does not compute them.
const ORDER: u32 = 4;

/// How O gives the lock up without a close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Row {
    /// It kills itself.
    Exit,
    Unlock,
}
/// The last store of O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cut {
    /// A lane store before the last one.
    Body,
    Last,
    Clean,
    Dirty,
}
/// What M does between O and S.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Chain {
    None,
    /// Takes the lock and releases it.
    A,
    /// Opens as a successor does and stops after its first lane store.
    B,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    /// H makes one of O's stores in its place: nothing may be reported.
    K0,
    /// CLEAN is missing until the owner word has been read.
    K1a,
    /// The last lane store is missing until the first pass has ended.
    K1b,
}
impl Row {
    pub const ALL: [Self; 2] = [Self::Exit, Self::Unlock];
    pub fn name(self) -> &'static str {
        ["Q1", "Q2"][self as usize]
    }
}
impl Cut {
    pub fn name(self) -> &'static str {
        ["body", "last", "CLEAN", "DIRTY"][self as usize]
    }
}

/// One control line, run in full before and again after the measurement.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub control: Control,
    pub row: Row,
    pub position: &'static str,
}
impl Line {
    pub fn name(&self) -> &'static str {
        ["K0", "K1a", "K1b"][self.control as usize]
    }
}
pub const LINES: [Line; 6] = {
    const fn line(control: Control, row: Row, position: &'static str) -> Line {
        Line {
            control,
            row,
            position,
        }
    }
    [
        line(Control::K0, Row::Exit, "mixed"),
        line(Control::K0, Row::Unlock, "mixed"),
        line(Control::K1a, Row::Exit, "CLEAN"),
        line(Control::K1b, Row::Exit, "lo"),
        line(Control::K1b, Row::Exit, "hi"),
        line(Control::K1b, Row::Exit, "u64"),
    ]
};

/// The size of a run. Only [`Shape::FULL`] counts as evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shape {
    pub units: u32,
    /// Trials of one control line in one pass.
    pub controls: u32,
}
/// Trials of a unit: 20 of Q1, 200 of Q2.
pub const UNIT_TRIALS: u32 = 220;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot {
    Control { post: bool, line: usize, index: u32 },
    Measure { unit: u32, position: u32 },
}
impl Shape {
    pub const FULL: Self = Self {
        units: 500,
        controls: 200,
    };
    pub fn pass(self) -> u32 {
        LINES.len() as u32 * self.controls
    }
    pub fn slots(self) -> u32 {
        2 * self.pass() + self.units * UNIT_TRIALS
    }
    pub fn slot(self, slot: u32) -> Slot {
        let measured = self.units * UNIT_TRIALS;
        let control = |post, at: u32| Slot::Control {
            post,
            line: (at / self.controls) as usize,
            index: at % self.controls,
        };
        match slot.checked_sub(self.pass()) {
            None => control(false, slot),
            Some(at) if at < measured => Slot::Measure {
                unit: at / UNIT_TRIALS,
                position: at % UNIT_TRIALS,
            },
            Some(at) => control(true, at - measured),
        }
    }
    pub fn planned(self, row: Row) -> u32 {
        self.units * [20, 200][row as usize]
    }
}

/// A store to the owner word or a lane. A pair is one 64-bit store to both halves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Store {
    pub place: usize,
    pub pair: bool,
    pub value: [u32; 2],
}
impl Store {
    pub fn word(place: usize, value: u32) -> Self {
        Self {
            place,
            pair: false,
            value: [value, 0],
        }
    }
    pub fn apply(&self, memory: &mut Memory) {
        memory[self.place] = self.value[0];
        if self.pair {
            memory[self.place + 1] = self.value[1];
        }
    }
}
/// One step of O's script.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Op {
    /// Read the owner word into `conf.o<n>`.
    Confirm(u8),
    Store(Store),
    Barrier,
    Session,
    /// Go to the planned CPU.
    Move,
}

/// The store that H makes in O's place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Held {
    /// Index in [`Plan::ops`].
    pub at: usize,
    pub store: Store,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub slot: Slot,
    pub trial: u32,
    pub row: Row,
    pub cut: Cut,
    pub chain: Chain,
    pub control: Option<Control>,
    pub baseline: Memory,
    /// O's script. Its last store ends it, and the release follows that store directly.
    pub ops: Vec<Op>,
    pub held: Option<Held>,
    /// M's one store after its DIRTY (chain B).
    pub middle: Option<Store>,
    pub cpu_o: u8,
    pub cpu_s: u8,
    pub cpu_m: u8,
    pub cpu_move: Option<u8>,
    /// The memory-copy threads run.
    pub load: bool,
    pub spin_ns: u32,
    /// The first pass starts at the lane O stored last, unless O stored none.
    pub first_lane: Option<usize>,
    pub late20: bool,
    pub order: Rng,
}

/// Every trial stores its own values: `op` is 0 to 59 for O, 128 to 142 for the baseline and
/// 160 for M.
const fn lane_value(trial: u32, op: u32) -> [u32; 2] {
    let n = trial * 256 + op;
    [mix(n), mix(n | 1 << 31)]
}
const BASE_OP: u32 = 128;
const M_OP: u32 = 160;

/// The even sequence of a trial's baseline. The block does not change after it.
pub const fn baseline_seq(trial: u32) -> u32 {
    2 * trial
}
pub fn baseline(trial: u32) -> Memory {
    let mut memory = [0; PLACES];
    for i in 0..LANES {
        let value = lane_value(trial, BASE_OP + i as u32);
        memory[lane(i, 0)] = value[0];
        memory[lane(i, 1)] = value[1];
    }
    memory[SEQ] = baseline_seq(trial);
    for i in 0..8 {
        memory[SEQ + 1 + i] = payload(baseline_seq(trial), i as u32);
    }
    memory
}

type Case = (Row, Cut, Chain, Option<(Line, u32)>);
fn case(seed: u64, slot: Slot) -> Case {
    let (unit, position) = match slot {
        Slot::Control { line, index, .. } => {
            let line = LINES[line];
            let cut = match line.control {
                Control::K0 if index.is_multiple_of(2) => Cut::Last,
                Control::K0 | Control::K1a => Cut::Clean,
                Control::K1b => Cut::Last,
            };
            return (line.row, cut, Chain::None, Some((line, index)));
        }
        Slot::Measure { unit, position } => (unit, position),
    };
    let order = Rng::of(seed, UNIT, unit).shuffled(UNIT_TRIALS as usize);
    let code = order[position as usize];
    let row = if code < 20 { Row::Exit } else { Row::Unlock };
    // One chain trial at a lane store before the last and one at the last, bodies A and B in
    // turn.
    let (body, last) = [(Chain::A, Chain::B), (Chain::B, Chain::A)][(unit % 2) as usize];
    let (cut, chain) = match code % 20 {
        0 => (Cut::Body, body),
        1..9 => (Cut::Body, Chain::None),
        9 => (Cut::Last, last),
        10..14 => (Cut::Last, Chain::None),
        14..19 => (Cut::Clean, Chain::None),
        _ => (Cut::Dirty, Chain::None),
    };
    (row, cut, chain, None)
}

impl Plan {
    pub fn new(seed: u64, shape: Shape, slot: u32, trial: u32) -> Self {
        let place = shape.slot(slot);
        let (row, cut, chain, line) = case(seed, place);
        let control = line.map(|(line, _)| line.control);
        let part = line.map_or("", |(line, _)| line.position);
        let mut rng = Rng::of(seed, TRIAL, trial);
        let spin_ns = rng.below(50_001);

        // The body: 1 to 60 lane operations, a barrier after each group of 1 to 8.
        let count = 1 + rng.below(60);
        let mut lanes: Vec<_> = (0..count)
            .map(|_| (rng.below(LANES as u32) as usize, rng.coin()))
            .collect();
        let last = lanes.last_mut().expect("at least one lane operation");
        if control == Some(Control::K1b) {
            last.1 = part == "u64";
        } else if count == 1 && cut == Cut::Body {
            // A store before the last one needs two.
            last.1 = false;
        }
        let mut ops = vec![
            Op::Confirm(0),
            Op::Store(Store::word(OWNER, DIRTY)),
            Op::Barrier,
            Op::Confirm(1),
        ];
        let body = ops.len();
        let mut group = 1 + rng.below(8);
        for (i, &(at, pair)) in lanes.iter().enumerate() {
            let value = lane_value(trial, i as u32);
            if pair {
                ops.push(Op::Store(Store {
                    place: lane(at, 0),
                    pair,
                    value,
                }));
            } else {
                for (high, value) in value.into_iter().enumerate() {
                    ops.push(Op::Store(Store::word(lane(at, high), value)));
                }
            }
            group -= 1;
            if group == 0 {
                ops.push(Op::Barrier);
                group = 1 + rng.below(8);
            }
        }
        if ops.last() != Some(&Op::Barrier) {
            ops.push(Op::Barrier);
        }
        // The close, up to its last store.
        ops.extend([
            Op::Confirm(2),
            Op::Session,
            Op::Store(Store::word(OWNER, CLEAN)),
        ]);
        let stores: Vec<usize> = (0..ops.len())
            .filter(|&i| matches!(ops[i], Op::Store(_)))
            .collect();
        let in_body = stores.len() - 2;
        let number = match cut {
            Cut::Dirty => 0,
            Cut::Body => 1 + rng.below(in_body as u32 - 1) as usize,
            // With `lo` the low half is the missing store, and the high half is never made.
            Cut::Last => in_body - usize::from(part == "lo"),
            Cut::Clean => in_body + 1,
        };
        ops.truncate(stores[number] + 1);

        let held = line.map(|(line, index)| {
            let at = match line.control {
                Control::K0 => stores[[0, number.div_ceil(2), number][(index % 3) as usize]],
                Control::K1a | Control::K1b => stores[number],
            };
            let Op::Store(store) = ops[at] else {
                unreachable!("only stores are held")
            };
            Held { at, store }
        });

        // O changes its CPU before the body or in the middle of it, never after its last store.
        let before = number.saturating_sub(1);
        let choice = rng.below(4);
        let cpus = Rng::of(seed, CPUS, slot / 16).shuffled(16)[(slot % 16) as usize] as u8;
        let (cpu_o, cpu_s) = (cpus / 4, cpus % 4);
        let target = (cpu_o + 1 + rng.below(3) as u8) % 4;
        let moves = choice >= 2 && control.is_none() && cut != Cut::Dirty;
        if moves {
            let at = if choice == 3 && before >= 2 {
                stores[before / 2] + 1
            } else {
                body
            };
            ops.insert(at, Op::Move);
        }

        let cpu_m = rng.below(4) as u8;
        let (m_lane, m_pair) = (rng.below(LANES as u32) as usize, rng.coin());
        let from_last = rng.coin();
        let late20 = rng.below(100) == 0 && control.is_none();
        let value = lane_value(trial, M_OP);
        let middle = (chain == Chain::B).then_some(Store {
            place: lane(m_lane, 0),
            pair: m_pair,
            value: [value[0], if m_pair { value[1] } else { 0 }],
        });
        let last_lane = ops.iter().rev().find_map(|op| match op {
            Op::Store(store) if store.place != OWNER => Some((store.place - 1) / 2),
            _ => None,
        });
        Self {
            slot: place,
            trial,
            row,
            cut,
            chain,
            control,
            baseline: baseline(trial),
            ops,
            held,
            middle,
            cpu_o,
            cpu_s,
            cpu_m,
            cpu_move: moves.then_some(target),
            load: matches!(place, Slot::Measure { unit, .. } if unit % 2 == 1),
            spin_ns,
            first_lane: last_lane.filter(|_| from_last),
            late20,
            order: Rng::of(seed, ORDER, trial),
        }
    }

    /// The store that O leaves out until S asks H for it. In K0 the store is only delegated.
    pub fn withheld(&self) -> Option<Held> {
        self.held.filter(|_| self.control != Some(Control::K0))
    }

    /// The stores of O and M in order, each with "its writer completed it itself": it made a
    /// later read of link SRAM before its release. H reads its store back: at once in K0, and
    /// later, once `helped`, in the other controls.
    pub fn stores(&self, helped: bool) -> Vec<(Store, bool)> {
        let read = self
            .ops
            .iter()
            .rposition(|op| matches!(op, Op::Confirm(_) | Op::Session));
        let mut all: Vec<_> = self
            .ops
            .iter()
            .enumerate()
            .filter_map(|(i, op)| match op {
                Op::Store(store) => {
                    let by_h = self.held.is_some_and(|held| held.at == i)
                        && (helped || self.control == Some(Control::K0));
                    Some((*store, by_h || read.is_some_and(|read| read > i)))
                }
                _ => None,
            })
            .collect();
        if let Some(store) = self.middle {
            all.push((Store::word(OWNER, DIRTY), true));
            all.push((store, false));
        }
        all
    }

    /// No planned value may look like a dead link, and every store stays in the owner word and
    /// the lanes.
    pub fn check(&self) -> Result<(), String> {
        let stores = self.stores(false);
        let values = stores.iter().flat_map(|(store, _)| store.value);
        let inside = |store: &Store| {
            store.place < SEQ && (!store.pair || store.place != OWNER && store.place % 2 == 1)
        };
        if self.trial >= 1 << 23
            || self
                .baseline
                .iter()
                .copied()
                .chain(values)
                .any(|v| v == u32::MAX)
            || !stores.iter().all(|(store, _)| inside(store))
        {
            return Err(format!("trial {} leaves the plan's range", self.trial));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: u64 = 0x0123_4567_89ab_cdef;

    #[test]
    fn a_unit_has_its_quotas() {
        let shape = Shape {
            units: 4,
            controls: 1,
        };
        for unit in 0..4 {
            let mut cuts = [[0; 4]; 2];
            let mut chains = [[0; 3]; 2];
            for position in 0..UNIT_TRIALS {
                let slot = shape.pass() + unit * UNIT_TRIALS + position;
                let plan = Plan::new(SEED, shape, slot, 1 + slot);
                plan.check().unwrap();
                cuts[plan.row as usize][plan.cut as usize] += 1;
                chains[plan.row as usize][plan.chain as usize] += 1;
                assert_eq!(plan.load, unit % 2 == 1);
            }
            assert_eq!(cuts, [[9, 5, 5, 1], [90, 50, 50, 10]]);
            assert_eq!(chains, [[18, 1, 1], [180, 10, 10]]);
        }
    }

    #[test]
    fn the_script_ends_with_its_last_store() {
        let shape = Shape::FULL;
        for trial in 1..3_000 {
            let plan = Plan::new(SEED, shape, trial * 37, trial);
            let Some(Op::Store(last)) = plan.ops.last() else {
                panic!("{plan:?}")
            };
            match plan.cut {
                Cut::Dirty => assert_eq!(*last, Store::word(OWNER, DIRTY)),
                Cut::Clean => assert_eq!(*last, Store::word(OWNER, CLEAN)),
                Cut::Body | Cut::Last => assert_ne!(last.place, OWNER),
            }
            let moved = plan.ops.iter().position(|op| *op == Op::Move);
            assert_eq!(moved.is_some(), plan.cpu_move.is_some());
            assert!(moved.is_none_or(|at| at >= 4 && at + 1 < plan.ops.len()));
            // Only H, in K0, reads the last store back.
            let by_h = plan.control == Some(Control::K0)
                && plan.held.is_some_and(|held| held.at == plan.ops.len() - 1);
            assert!(
                plan.stores(false)
                    .last()
                    .is_some_and(|(_, done)| *done == by_h)
            );
        }
    }

    #[test]
    fn every_ordered_cpu_pair_occurs_in_sixteen_slots() {
        let mut pairs: Vec<_> = (32..48)
            .map(|slot| Plan::new(SEED, Shape::FULL, slot, 1 + slot))
            .map(|plan| (plan.cpu_o, plan.cpu_s))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        assert_eq!(pairs.len(), 16);
    }
}
