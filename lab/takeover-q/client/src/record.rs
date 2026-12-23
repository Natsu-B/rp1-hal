//! Every value a trial saves, in one fixed order, and what each must be.
//!
//! The log holds the saved values as their differences from the expected ones, with a checksum
//! over all of them: `verify.py` recovers each value from its own computation of the plan.
use crate::observer::fence;
use crate::plan::*;

/// Groups of saved values, each with a bit in [`Record::present`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    /// The end state of the trial before, read again.
    Boundary,
    /// The baseline read back, then the unused LAB word.
    Baseline,
    /// RP1's raw answer to `ARM`, then its two counters.
    Arm,
    /// O: `conf.o0..2`, the result of its unlock.
    O,
    /// M: `dec.m`, `conf.m0..1`, the result of its unlock.
    M,
    /// S: the discarded owner word, then `dec`.
    S,
    /// The lanes right after the open.
    Pass1,
    /// The owner word and the lanes, at least 1 ms later.
    Late,
    /// The same, 20 ms after `Late`.
    Late20,
    /// Sequence, result and RP1's two counters.
    Fence,
    /// RP1's final counters.
    Freeze,
    /// The first wrong value that RP1 read.
    Evidence,
    /// H's readback.
    Held,
}
impl Part {
    pub const ALL: [(Self, usize); 13] = [
        (Self::Boundary, PLACES),
        (Self::Baseline, PLACES + 1),
        (Self::Arm, 11),
        (Self::O, 4),
        (Self::M, 4),
        (Self::S, 2),
        (Self::Pass1, 30),
        (Self::Late, 31),
        (Self::Late20, 31),
        (Self::Fence, 4),
        (Self::Freeze, 2),
        (Self::Evidence, 9),
        (Self::Held, 2),
    ];
    pub const fn start(self) -> usize {
        let (mut at, mut i) = (0, 0);
        while i < self as usize {
            at += Self::ALL[i].1;
            i += 1;
        }
        at
    }
    pub const fn bit(self) -> u32 {
        1 << self as u32
    }
}
pub const VALUES: usize = Part::Held.start() + 2;
pub type Values = [u32; VALUES];
/// The result of an unlock in [`Part::O`] and [`Part::M`].
pub const RELEASED: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Valid,
    /// A worker never came up, so O never held the lock. Repeated under a new number.
    Invalid,
    Unexplained,
    /// A try for a held lock succeeded.
    Lock,
    /// The end of the boot: the last boundary and the clean end.
    End,
}

#[derive(Clone, Copy, Default)]
pub struct Meta {
    /// S's first try for the lock failed.
    pub contended: bool,
    /// O and S: planned, at the start, at the end. M: planned, actual.
    pub cpus: [u8; 8],
    /// `waitpid` status of O, M and H, or all ones.
    pub ended: [u32; 3],
    /// The clock before O's last store, and after each lock.
    pub last_store_ns: u64,
    pub middle_locked_ns: u64,
    pub locked_ns: u64,
    /// From the end of the pass before to the start of the late passes.
    pub late_ns: u32,
    pub late20_ns: u32,
    pub trial_us: u32,
}

/// The saved values of one trial. `present` says which parts were reached.
#[derive(Clone)]
pub struct Record {
    pub trial: u32,
    pub slot: u32,
    pub kind: Kind,
    pub present: u32,
    pub values: Values,
    pub meta: Meta,
}
pub const MAGIC: [u8; 4] = *b"TQ5S";

impl Record {
    pub fn new(trial: u32, slot: u32) -> Self {
        Self {
            trial,
            slot,
            kind: Kind::Valid,
            present: 0,
            values: [0; VALUES],
            meta: Meta {
                ended: [u32::MAX; 3],
                cpus: [u8::MAX; 8],
                ..Meta::default()
            },
        }
    }
    pub fn save(&mut self, part: Part, values: &[u32]) {
        self.present |= part.bit();
        self.values[part.start()..][..values.len()].copy_from_slice(values);
    }
    pub fn get(&self, part: Part, at: usize) -> u32 {
        self.values[part.start() + at]
    }

    /// The record as the log holds it. All fields are little endian.
    pub fn encode(&self, expected: &Values) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        let m = &self.meta;
        out.extend(MAGIC);
        out.extend([0; 2]); // the length, below
        out.extend([self.kind as u8, u8::from(m.contended)]);
        for word in [self.trial, self.slot, self.present] {
            out.extend(word.to_le_bytes());
        }
        out.extend(m.cpus);
        out.extend(m.ended.iter().flat_map(|w| w.to_le_bytes()));
        for word in [m.last_store_ns, m.middle_locked_ns, m.locked_ns] {
            out.extend(word.to_le_bytes());
        }
        for word in [m.late_ns, m.late20_ns, m.trial_us] {
            out.extend(word.to_le_bytes());
        }
        let bytes: Vec<u8> = self.values.iter().flat_map(|v| v.to_le_bytes()).collect();
        out.extend(rp1_proto::note::crc32(&bytes).to_le_bytes());
        for (i, value) in self.values.iter().enumerate() {
            if *value != expected[i] {
                out.extend((i as u16).to_le_bytes());
                out.extend(value.to_le_bytes());
            }
        }
        let len = out.len() as u16;
        out[4..6].copy_from_slice(&len.to_le_bytes());
        out
    }
}

/// The expected parts and values of a trial, and the memory it leaves.
pub struct Expected {
    pub present: u32,
    pub values: Values,
    pub end: Memory,
}
impl Expected {
    fn save(&mut self, part: Part, values: &[u32]) {
        self.present |= part.bit();
        self.values[part.start()..][..values.len()].copy_from_slice(values);
    }

    /// Before the first trial everything is 0.
    fn begin(before: &Memory, trial: u32) -> Self {
        let mut e = Self {
            present: 0,
            values: [0; VALUES],
            end: baseline(trial),
        };
        let end = e.end;
        e.save(Part::Boundary, before);
        e.save(Part::Baseline, &end);
        e
    }

    /// The last record of a boot: a boundary, then one clean section and a CLEAN owner word.
    pub fn end(before: &Memory, trial: u32) -> Self {
        let mut e = Self::begin(before, trial);
        e.end[..SEQ].copy_from_slice(&before[..SEQ]);
        e.end[OWNER] = CLEAN;
        let end = e.end;
        e.save(Part::Baseline, &end);
        e
    }

    /// A trial whose O never came up.
    pub fn invalid(before: &Memory, trial: u32) -> Self {
        let mut e = Self::begin(before, trial);
        let end = e.end;
        e.save(Part::Arm, &end[SEQ..]);
        e.save(Part::Fence, &[end[SEQ], fence::GOOD]);
        e.save(Part::Freeze, &[0, 0]);
        e
    }

    /// Follow the trial as if every store landed in its place, also in a control:
    /// [`witness`] says what a control must show instead.
    pub fn trial(before: &Memory, plan: &Plan) -> Self {
        let mut e = Self::invalid(before, plan.trial);
        let mut memory = plan.baseline;
        let mut o = [0; 4];
        for op in &plan.ops {
            match *op {
                Op::Confirm(n) => o[usize::from(n)] = memory[OWNER],
                Op::Store(store) => store.apply(&mut memory),
                _ => {}
            }
        }
        e.save(Part::O, &o);
        if plan.chain != Chain::None {
            let mut m = [0; 4];
            if let Some(store) = plan.middle {
                m = [memory[OWNER], memory[OWNER], DIRTY, 0];
                memory[OWNER] = DIRTY;
                store.apply(&mut memory);
            }
            e.save(Part::M, &m);
        }
        e.save(Part::S, &[memory[OWNER], memory[OWNER]]);
        e.save(Part::Pass1, &memory[1..SEQ]);
        e.save(Part::Late, &memory[..SEQ]);
        if plan.late20 {
            e.save(Part::Late20, &memory[..SEQ]);
        }
        if let Some(held) = plan.held {
            e.save(Part::Held, &held.store.value);
            if !held.store.pair {
                e.values[Part::Held.start() + 1] = 0;
            }
        }
        e.end = memory;
        e
    }

    /// RP1's evidence exists only if it counted a wrong value.
    pub fn settle(&mut self, record: &Record) {
        if record.get(Part::Freeze, 1) != 0 {
            let block = baseline(record.trial);
            self.save(Part::Evidence, &block[SEQ..]);
        }
    }
}

/// Whether a value has one right answer. The others are logged only.
fn graded(index: usize) -> bool {
    let is = |part: Part, words: &[usize]| words.iter().any(|w| index == part.start() + w);
    // RP1 reads the block again right after it has answered, so `ACCEPTED` moves on at once.
    !(is(Part::Arm, &[9])
        || is(Part::S, &[0])
        || is(Part::Fence, &[2, 3])
        || is(Part::Freeze, &[0]))
}

/// The worst wins.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Class {
    /// A store to link SRAM whose writer had not completed it itself.
    B,
    /// A store that its writer had completed.
    X,
    /// A value that nobody stored there.
    U,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Difference {
    pub check: &'static str,
    pub place: String,
    pub got: u32,
    pub want: u32,
    pub class: Class,
}

/// Exactly the differences that a trial of a control must show: K1a and K1b read the owner word
/// or the lane as it was before the missing store.
pub fn witness(plan: &Plan) -> Vec<Difference> {
    let Some(held) = plan.withheld() else {
        return Vec::new();
    };
    let mut before = plan.baseline;
    for op in &plan.ops[..held.at] {
        if let Op::Store(store) = op {
            store.apply(&mut before);
        }
    }
    let check = match plan.control {
        Some(Control::K1a) => "dec",
        _ => "pass1",
    };
    let halves = if held.store.pair { 2 } else { 1 };
    (0..halves)
        .map(|i| Difference {
            check,
            place: place_name(held.store.place + i),
            got: before[held.store.place + i],
            want: held.store.value[i],
            class: Class::B,
        })
        .collect()
}

/// The values of one place in the order they were stored, each with "completed by its writer".
struct History(Vec<(Store, bool)>);
impl History {
    /// `helped`: S reads after H has made and read back the store that O left out.
    fn of(plan: &Plan, helped: bool) -> Self {
        Self(plan.stores(helped))
    }
    fn class(&self, first: &Memory, place: usize, got: u32, seen: bool) -> Class {
        let mut all = vec![(first[place], true)];
        for (store, done) in &self.0 {
            if store.place == place {
                all.push((store.value[0], *done));
            } else if store.pair && store.place + 1 == place {
                all.push((store.value[1], *done));
            }
        }
        let Some(at) = all.iter().rposition(|(value, _)| *value == got) else {
            return Class::U;
        };
        // Every newer store is missing. If the newest had been seen, the old one may instead
        // have landed late. The worse of the two counts.
        let from = if seen { at } else { at + 1 };
        let done = all[from..].iter().any(|(_, done)| *done);
        if done { Class::X } else { Class::B }
    }
}

fn place_name(place: usize) -> String {
    match place {
        OWNER => "OWNER".into(),
        SEQ => "seq".into(),
        p if p > SEQ => format!("w{}", p - SEQ - 1),
        p => format!("L{}.{}", (p - 1) / 2, ["lo", "hi"][(p - 1) % 2]),
    }
}

/// Every difference of `record` from `expected`, whose trial began on `before`. `prior` is the
/// trial that left `before`, if O ran in it.
pub fn differences(
    record: &Record,
    expected: &Expected,
    plan: Option<&Plan>,
    prior: Option<&Plan>,
) -> Vec<Difference> {
    let mut found = Vec::new();
    let of = |plan: Option<&Plan>, helped| {
        plan.map_or(History(Vec::new()), |plan| History::of(plan, helped))
    };
    let (own, late, old) = (of(plan, false), of(plan, true), of(prior, true));
    let start = baseline(record.trial);
    let mut before = [0; PLACES];
    before.copy_from_slice(&expected.values[..PLACES]);
    // Baseline and ARM may still show the state that the baseline replaced.
    let replaced = |place: usize, got: u32| {
        if got == before[place] {
            Class::X
        } else {
            Class::U
        }
    };
    // O and M have read back the DIRTY that these reads must find.
    let confirmed = |got: u32| if got == 0 { Class::X } else { Class::U };
    let mut index = 0;
    for (part, len) in Part::ALL {
        for at in 0..len {
            let (got, want) = (record.values[index], expected.values[index]);
            let skip = record.present & part.bit() == 0
                || !graded(index)
                || got == want
                // An aborted worker saves nothing more.
                || got == 0 && record.kind != Kind::Valid && matches!(part, Part::O | Part::M);
            index += 1;
            if skip {
                continue;
            }
            // `dec` or `pass1` showed the newest value of this place, so an older one came back.
            let seen = |place: usize| {
                let (part, at) = match place {
                    OWNER => (Part::S, 1),
                    _ => (Part::Pass1, place - 1),
                };
                record.present & part.bit() != 0
                    && record.get(part, at) == expected.values[part.start() + at]
            };
            let (check, place, class) = match part {
                Part::Boundary => {
                    let first = prior.map_or(before, |plan| plan.baseline);
                    ("boundary", place_name(at), old.class(&first, at, got, true))
                }
                Part::Baseline if at == PLACES => ("baseline", "UNUSED".into(), Class::U),
                Part::Baseline => ("baseline", place_name(at), replaced(at, got)),
                Part::Arm if at >= 9 => ("arm", counter(at - 9), Class::U),
                Part::Arm => ("arm", place_name(SEQ + at), replaced(SEQ + at, got)),
                Part::O if at == RELEASED => ("release.o", "result".into(), Class::U),
                Part::O if at == 0 => ("conf.o0", place_name(OWNER), replaced(OWNER, got)),
                Part::O => (
                    ["", "conf.o1", "conf.o2"][at],
                    place_name(OWNER),
                    confirmed(got),
                ),
                Part::M if at == RELEASED => ("release.m", "result".into(), Class::U),
                Part::M => (
                    ["dec.m", "conf.m0", "conf.m1"][at],
                    place_name(OWNER),
                    confirmed(got),
                ),
                Part::S => (
                    "dec",
                    place_name(OWNER),
                    own.class(&start, OWNER, got, false),
                ),
                Part::Pass1 => (
                    "pass1",
                    place_name(1 + at),
                    own.class(&start, 1 + at, got, false),
                ),
                Part::Late | Part::Late20 => (
                    if part == Part::Late { "late" } else { "late20" },
                    place_name(at),
                    late.class(&start, at, got, seen(at)),
                ),
                Part::Fence if at == 0 => ("fence", place_name(SEQ), replaced(SEQ, got)),
                Part::Fence => ("fence", "result".into(), Class::X),
                Part::Freeze => ("bad", counter(at), Class::X),
                Part::Evidence => ("evid", place_name(SEQ + at), Class::X),
                Part::Held => ("held", "readback".into(), Class::U),
            };
            found.push(Difference {
                check,
                place,
                got,
                want,
                class,
            });
        }
    }
    found
}
fn counter(at: usize) -> String {
    ["ACCEPTED", "BAD"][at].into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `test_verify.py` has a test with the same number over the same trials.
    #[test]
    fn plan_and_expected_values_equal_those_of_the_verifier() {
        let shape = Shape {
            units: 2,
            controls: 3,
        };
        let mut before = [0; PLACES];
        let mut bytes = Vec::new();
        for slot in 0..shape.slots() {
            let plan = Plan::new(0x0123_4567_89ab_cdef, shape, slot, slot + 1);
            let expected = Expected::trial(&before, &plan);
            let head = [
                plan.row as u32,
                plan.cut as u32,
                plan.cpu_o.into(),
                plan.cpu_s.into(),
                plan.cpu_m.into(),
                plan.cpu_move.map_or(255, u32::from),
                expected.present,
            ];
            for word in head.iter().chain(&expected.values) {
                bytes.extend(word.to_le_bytes());
            }
            before = expected.end;
        }
        assert_eq!(rp1_proto::note::crc32(&bytes), 418_987_803);
    }
}
