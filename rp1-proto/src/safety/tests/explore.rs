//! Breadth-first enumeration of every reachable state of a model (v1.0 design §11.4).
//!
//! A state holds every actor's program counter, every shared word and the logical time; a step
//! is one action of one actor. Every interleaving is explored, without a preemption bound. A
//! property that breaks yields the shortest sequence of steps that reaches it. A search that
//! hits a limit (states, time or memory) fails: it never passes on a part of the state space.
//!
//! States are kept packed ([`Model::pack`]); every candidate is checked to unpack to itself, so
//! that two states never share their bytes. No step is stored: a counterexample's steps are
//! found again by expanding each state of its path. Only one search runs at a time in the test
//! process, so that the memory limit holds for the whole process.
extern crate std;
use std::collections::HashMap;
use std::fmt::{self, Debug, Write as _};
use std::rc::Rc;
use std::string::String;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::vec::Vec;

/// What the enumerator needs of a model.
pub(crate) trait Model {
    type State: Clone + Eq;
    /// One step of one actor, for the counterexample.
    type Step: Copy + Debug;
    fn initial(&self) -> Vec<Self::State>;
    /// A byte string that identifies the state, and the state it identifies.
    fn pack(&self, state: &Self::State) -> Vec<u8>;
    fn unpack(&self, bytes: &[u8]) -> Self::State;
    /// Every step from `state` and where it leads.
    fn successors(&self, state: &Self::State, next: &mut Vec<(Self::Step, Self::State)>);
    /// The property `state` breaks, if any. A message starts with the row, such as `A4:`.
    fn violation(&self, state: &Self::State) -> Option<String>;
    /// Whether `state` may have no successor. Any other state without one is a deadlock of the
    /// model, which could hide a violation, and fails the search.
    fn may_end(&self, _state: &Self::State) -> bool {
        false
    }
}

pub(crate) struct Limits {
    pub states: usize,
    pub time: Duration,
    pub memory: usize,
}
impl Limits {
    /// The limits of the design: beyond any of them the check fails.
    pub const DESIGN: Limits = Limits {
        states: 5_000_000,
        time: Duration::from_secs(120),
        memory: 1 << 30,
    };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stats {
    pub states: usize,
    pub transitions: u64,
    /// Steps from an initial state to the deepest state.
    pub depth: usize,
    pub elapsed: Duration,
    /// The larger of the counted bytes and the growth of the resident set.
    pub memory: usize,
}
impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} states, {} transitions, depth {}, {:.1} s, {:.0} MiB",
            self.states,
            self.transitions,
            self.depth,
            self.elapsed.as_secs_f64(),
            self.memory as f64 / (1 << 20) as f64
        )
    }
}

pub(crate) enum Outcome<S> {
    /// Every reachable state was visited and none breaks a property.
    Pass(Stats),
    /// A property breaks; `trace` leads there from an initial state, shortest first.
    Violation {
        property: String,
        trace: Vec<S>,
        stats: Stats,
    },
    /// A limit was hit: the search proves nothing.
    Exceeded { limit: &'static str, stats: Stats },
}
impl<S: Debug> Outcome<S> {
    /// The trace as one numbered step per line.
    pub(crate) fn describe(&self) -> String {
        let mut text = String::new();
        match self {
            Outcome::Pass(stats) => write!(text, "PASS: {stats}").unwrap(),
            Outcome::Exceeded { limit, stats } => {
                write!(text, "FAIL: exceeded the {limit} limit after {stats}").unwrap()
            }
            Outcome::Violation {
                property,
                trace,
                stats,
            } => {
                writeln!(text, "VIOLATION {property} ({stats}); steps:").unwrap();
                for (n, step) in trace.iter().enumerate() {
                    writeln!(text, "  {n:3} {step:?}").unwrap();
                }
            }
        }
        text
    }
}

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn resident() -> usize {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<usize>().ok())
        .map_or(0, |pages| pages * 4096)
}

/// Visit every state reachable from `model.initial()`.
pub(crate) fn explore<M: Model>(model: &M, limits: &Limits) -> Outcome<M::Step> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let resident_at_start = resident();
    // Per state beyond its bytes: the `Rc` counts and allocator header, the entry, the map slot.
    let overhead = 2 * size_of::<usize>() + 16 + size_of::<(Rc<[u8]>, u32)>() * 2;

    // `entries[i]`: a packed state and the entry it was reached from. BFS order: the queue is
    // the range of entries not expanded yet.
    let mut entries: Vec<(Rc<[u8]>, u32)> = Vec::new();
    let mut index: HashMap<Rc<[u8]>, u32> = HashMap::new();
    let mut bytes = 0usize;
    let (mut transitions, mut depth, mut level_end, mut memory) = (0u64, 0, 0, 0);
    let stats = |entries: &Vec<_>, transitions, depth, memory| Stats {
        states: entries.len(),
        transitions,
        depth,
        elapsed: start.elapsed(),
        memory,
    };
    let measure_memory = |entries: usize, bytes: usize| {
        let counted = bytes + entries * overhead;
        counted.max(resident().saturating_sub(resident_at_start))
    };
    let resource_limit = |stats: Stats| {
        let limit = if stats.elapsed > limits.time {
            "time"
        } else if stats.memory > limits.memory {
            "memory"
        } else {
            return None;
        };
        Some(Outcome::Exceeded { limit, stats })
    };
    // The steps from an initial state to entry `at`.
    let trace = |entries: &Vec<(Rc<[u8]>, u32)>, mut at: usize| {
        let mut path = std::vec![at];
        while entries[at].1 as usize != at {
            at = entries[at].1 as usize;
            path.push(at);
        }
        path.reverse();
        let mut next = Vec::new();
        path.windows(2)
            .map(|pair| {
                let (from, to) = (&entries[pair[0]].0, &entries[pair[1]].0);
                next.clear();
                model.successors(&model.unpack(from), &mut next);
                let step = next.iter().find(|(_, s)| model.pack(s)[..] == to[..]);
                step.expect("a step of the path").0
            })
            .collect::<Vec<_>>()
    };

    for state in model.initial() {
        let packed = model.pack(&state);
        assert!(model.unpack(&packed) == state, "pack and unpack disagree");
        if let Some(property) = model.violation(&state) {
            return Outcome::Violation {
                property,
                trace: Vec::new(),
                stats: stats(&entries, 0, 0, memory),
            };
        }
        if index.contains_key(packed.as_slice()) {
            continue;
        }
        let id = entries.len();
        bytes += packed.len();
        let packed: Rc<[u8]> = packed.into();
        index.insert(packed.clone(), id as u32);
        entries.push((packed, id as u32));
        if entries.len() > limits.states {
            return Outcome::Exceeded {
                limit: "state",
                stats: stats(&entries, 0, 0, memory),
            };
        }
    }
    level_end = level_end.max(entries.len());

    let mut next = Vec::new();
    let mut at = 0;
    while at < entries.len() {
        if at == level_end {
            depth += 1;
            level_end = entries.len();
        }
        if at % 4096 == 0 {
            memory = memory.max(measure_memory(entries.len(), bytes));
            if let Some(exceeded) = resource_limit(stats(&entries, transitions, depth, memory)) {
                return exceeded;
            }
        }
        let state = model.unpack(&entries[at].0);
        next.clear();
        model.successors(&state, &mut next);
        if next.is_empty() && !model.may_end(&state) {
            return Outcome::Violation {
                property: String::from("deadlock: a state without a successor"),
                trace: trace(&entries, at),
                stats: stats(&entries, transitions, depth, memory),
            };
        }
        for (step, successor) in next.drain(..) {
            transitions += 1;
            let packed = model.pack(&successor);
            assert!(
                model.unpack(&packed) == successor,
                "pack and unpack disagree"
            );
            if let Some(property) = model.violation(&successor) {
                let mut trace = trace(&entries, at);
                trace.push(step);
                return Outcome::Violation {
                    property,
                    stats: stats(&entries, transitions, trace.len(), memory),
                    trace,
                };
            }
            if index.contains_key(packed.as_slice()) {
                continue;
            }
            let id = entries.len();
            bytes += packed.len();
            let packed: Rc<[u8]> = packed.into();
            index.insert(packed.clone(), id as u32);
            entries.push((packed, at as u32));
            if entries.len() > limits.states {
                return Outcome::Exceeded {
                    limit: "state",
                    stats: stats(&entries, transitions, depth, memory),
                };
            }
        }
        at += 1;
    }
    memory = memory.max(measure_memory(entries.len(), bytes));
    let final_stats = stats(&entries, transitions, depth, memory);
    resource_limit(final_stats).unwrap_or(Outcome::Pass(final_stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    /// Two counters that each actor raises up to `max`; breaks when both reach `bad`.
    struct Counters {
        max: u8,
        bad: Option<(u8, u8)>,
    }
    impl Model for Counters {
        type State = (u8, u8);
        type Step = (&'static str, u8);
        fn initial(&self) -> Vec<(u8, u8)> {
            vec![(0, 0)]
        }
        fn pack(&self, &(a, b): &(u8, u8)) -> Vec<u8> {
            vec![a, b]
        }
        fn unpack(&self, bytes: &[u8]) -> (u8, u8) {
            (bytes[0], bytes[1])
        }
        fn successors(&self, &(a, b): &(u8, u8), next: &mut Vec<(Self::Step, (u8, u8))>) {
            if a < self.max {
                next.push((("a", a + 1), (a + 1, b)));
            }
            if b < self.max {
                next.push((("b", b + 1), (a, b + 1)));
            }
        }
        fn violation(&self, &state: &(u8, u8)) -> Option<String> {
            (Some(state) == self.bad).then(|| String::from("X: both"))
        }
        fn may_end(&self, &(a, b): &(u8, u8)) -> bool {
            a == self.max && b == self.max
        }
    }

    struct Repeated {
        bad_codec: bool,
        delay: Duration,
        checks: std::cell::Cell<usize>,
    }
    impl Model for Repeated {
        type State = bool;
        type Step = ();

        fn initial(&self) -> Vec<bool> {
            vec![false]
        }

        fn pack(&self, state: &bool) -> Vec<u8> {
            vec![u8::from(*state && !self.bad_codec)]
        }

        fn unpack(&self, bytes: &[u8]) -> bool {
            bytes[0] != 0
        }

        fn successors(&self, _: &bool, next: &mut Vec<((), bool)>) {
            std::thread::sleep(self.delay);
            next.push(((), self.bad_codec));
        }

        fn violation(&self, _: &bool) -> Option<String> {
            self.checks.set(self.checks.get() + 1);
            None
        }
    }

    #[test]
    #[should_panic(expected = "pack and unpack disagree")]
    fn a_duplicate_key_does_not_hide_a_bad_codec() {
        let model = Repeated {
            bad_codec: true,
            delay: Duration::ZERO,
            checks: std::cell::Cell::new(0),
        };
        explore(&model, &Limits::DESIGN);
    }

    #[test]
    fn checks_the_property_even_for_a_duplicate_key() {
        let model = Repeated {
            bad_codec: false,
            delay: Duration::ZERO,
            checks: std::cell::Cell::new(0),
        };
        assert!(matches!(explore(&model, &Limits::DESIGN), Outcome::Pass(_)));
        assert_eq!(model.checks.get(), 2);
    }

    #[test]
    fn the_last_batch_is_subject_to_the_time_limit() {
        let model = Repeated {
            bad_codec: false,
            delay: Duration::from_millis(100),
            checks: std::cell::Cell::new(0),
        };
        let limits = Limits {
            time: Duration::from_millis(50),
            ..Limits::DESIGN
        };
        let outcome = explore(&model, &limits);
        assert!(
            matches!(&outcome, Outcome::Exceeded { limit: "time", .. }),
            "{}",
            outcome.describe()
        );
    }

    #[test]
    fn the_last_batch_is_subject_to_the_memory_limit() {
        let limits = Limits {
            memory: 1024,
            ..Limits::DESIGN
        };
        let outcome = explore(&Counters { max: 9, bad: None }, &limits);
        assert!(
            matches!(
                &outcome,
                Outcome::Exceeded {
                    limit: "memory",
                    ..
                }
            ),
            "{}",
            outcome.describe()
        );
    }

    #[test]
    fn visits_every_state_once() {
        let Outcome::Pass(stats) = explore(&Counters { max: 9, bad: None }, &Limits::DESIGN) else {
            panic!()
        };
        assert_eq!(
            (stats.states, stats.transitions, stats.depth),
            (100, 180, 18)
        );
    }

    #[test]
    fn a_violation_has_a_shortest_trace() {
        let model = Counters {
            max: 9,
            bad: Some((2, 3)),
        };
        let Outcome::Violation {
            property, trace, ..
        } = explore(&model, &Limits::DESIGN)
        else {
            panic!()
        };
        assert_eq!(property, "X: both");
        assert_eq!(trace.len(), 5);
        assert_eq!(trace.iter().filter(|(actor, _)| *actor == "a").count(), 2);
    }

    #[test]
    fn a_limit_fails_instead_of_passing() {
        let limits = Limits {
            states: 50,
            ..Limits::DESIGN
        };
        let outcome = explore(&Counters { max: 9, bad: None }, &limits);
        assert!(matches!(outcome, Outcome::Exceeded { limit: "state", .. }));
    }
}
