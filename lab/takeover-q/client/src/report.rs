//! The verdict of each trial and the text lines of a boot. `verify.py` computes the same lines
//! from the records and compares them.
use crate::plan::*;
use crate::record::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Why {
    Violation,
    Unexplained,
    Control,
    Supervisor,
}
impl Why {
    fn name(self) -> &'static str {
        ["violation", "unexplained", "control", "supervisor"][self as usize]
    }
}

#[derive(Default)]
struct Cell {
    valid: u32,
    invalid: u32,
    violations: u32,
    unexplained: u32,
    /// By [`Cut`] and by [`Chain`].
    cuts: [u32; 4],
    chains: [u32; 3],
    moved: u32,
    same_cpu: u32,
    gaps: Vec<u64>,
}
#[derive(Default)]
struct ControlLine {
    ran: u32,
    witnessed: u32,
    invalid: u32,
}

/// What stays of a finished trial for the next boundary.
pub struct Prior {
    pub end: Memory,
    pub plan: Option<Plan>,
}

pub struct Report {
    boot: u32,
    shape: Shape,
    cells: [Cell; 2],
    line: ControlLine,
    trials: u32,
    violated: bool,
    boundary_last: &'static str,
    pub prior: Prior,
    pub lines: Vec<String>,
}

const CELL: &str = "path=BAR2 arm=keep";
/// A boot is not qualified once more than 1 % of a cell's or a control line's trials needed a
/// repeat.
fn too_many(invalid: u32, planned: u32) -> bool {
    invalid * 100 > planned
}

impl Report {
    pub fn new(boot: u32, shape: Shape) -> Self {
        Self {
            boot,
            shape,
            cells: Default::default(),
            line: ControlLine::default(),
            trials: 0,
            violated: false,
            boundary_last: "none",
            prior: Prior {
                end: [0; PLACES],
                plan: None,
            },
            lines: Vec::new(),
        }
    }

    fn row(plan: Option<&Plan>) -> (String, &'static str) {
        match plan {
            None => ("-".into(), "-"),
            Some(plan) => (
                match plan.slot {
                    Slot::Control { line, .. } => LINES[line].name().into(),
                    Slot::Measure { .. } => plan.row.name().into(),
                },
                plan.cut.name(),
            ),
        }
    }
    fn difference(&mut self, trial: u32, plan: Option<&Plan>, d: &Difference) {
        let (row, cut) = Self::row(plan);
        self.lines.push(format!(
            "TQ DIFF boot={} trial={trial} row={row} {CELL} cut={cut} check={} loc={} got={:#010x} want={:#010x} class={:?}",
            self.boot, d.check, d.place, d.got, d.want, d.class
        ));
    }

    /// Grade a finished trial. `Some` ends the boot.
    pub fn trial(&mut self, record: &Record, expected: Expected, plan: Plan) -> Option<Why> {
        let found = differences(record, &expected, Some(&plan), self.prior.plan.as_ref());
        self.grade(record, expected, plan, found)
    }

    fn grade(
        &mut self,
        record: &Record,
        expected: Expected,
        plan: Plan,
        found: Vec<Difference>,
    ) -> Option<Why> {
        self.trials += 1;
        let prior = std::mem::replace(
            &mut self.prior,
            Prior {
                end: expected.end,
                plan: None,
            },
        );
        let (boundary, mut own): (Vec<_>, Vec<_>) =
            found.into_iter().partition(|d| d.check == "boundary");
        if record.kind == Kind::Lock {
            own.push(Difference {
                check: "lock",
                place: "byte15".into(),
                got: 1,
                want: 0,
                class: Class::U,
            });
        }
        for d in &boundary {
            let trial = prior.plan.as_ref().map_or(record.trial, |plan| plan.trial);
            self.difference(trial, prior.plan.as_ref(), d);
        }
        // What a control must show is neither a line nor a violation. Anything else is both.
        let planned = witness(&plan);
        let shown = planned.iter().all(|d| own.contains(d));
        if record.kind != Kind::Invalid {
            own.retain(|d| !planned.contains(d));
        }
        for d in &own {
            self.difference(record.trial, Some(&plan), d);
        }
        let violated = !boundary.is_empty() || !own.is_empty();
        if let Some(plan) = &prior.plan
            && !boundary.is_empty()
            && plan.control.is_none()
        {
            self.cells[plan.row as usize].violations += 1;
        }

        let mut lost = false;
        let mut limit = false;
        match plan.slot {
            Slot::Control { post, line, .. } => {
                match record.kind {
                    Kind::Invalid => {
                        self.line.invalid += 1;
                        limit = too_many(self.line.invalid, self.shape.controls);
                    }
                    kind => {
                        self.line.ran += 1;
                        let witnessed = kind == Kind::Valid
                            && own.is_empty()
                            && shown
                            && record.present == expected.present;
                        self.line.witnessed += u32::from(witnessed);
                        lost = !witnessed;
                    }
                }
                let stops = violated || lost || limit;
                if stops || self.line.ran == self.shape.controls {
                    self.control_line(post, line);
                }
            }
            Slot::Measure { .. } => {
                let planned = self.shape.planned(plan.row);
                let cell = &mut self.cells[plan.row as usize];
                cell.violations += u32::from(!own.is_empty());
                match record.kind {
                    Kind::Valid => {
                        cell.valid += 1;
                        cell.cuts[plan.cut as usize] += 1;
                        cell.chains[plan.chain as usize] += 1;
                        cell.moved += u32::from(plan.cpu_move.is_some());
                        let cpu = plan.cpu_move.unwrap_or(plan.cpu_o);
                        cell.same_cpu += u32::from(cpu == plan.cpu_s);
                        cell.gaps.push(
                            record
                                .meta
                                .locked_ns
                                .saturating_sub(record.meta.last_store_ns),
                        );
                    }
                    Kind::Invalid => {
                        cell.invalid += 1;
                        limit = too_many(cell.invalid, planned);
                    }
                    Kind::Unexplained => cell.unexplained += 1,
                    Kind::Lock | Kind::End => {}
                }
            }
        }
        self.violated |= violated;
        if record.kind != Kind::Invalid {
            self.prior.plan = Some(plan);
        }
        if record.kind == Kind::Unexplained {
            Some(Why::Unexplained)
        } else if violated {
            Some(Why::Violation)
        } else if lost {
            Some(Why::Control)
        } else if limit {
            Some(Why::Supervisor)
        } else {
            None
        }
    }

    fn control_line(&mut self, post: bool, line: usize) {
        let done = std::mem::take(&mut self.line);
        let (spec, planned) = (LINES[line], self.shape.controls);
        let pass = done.ran == planned && done.witnessed == planned;
        self.lines.push(format!(
            "TQ CTL boot={} pass={} ctl={} {CELL} rel={} order=- pos={} planned={planned} ran={} witnessed={} verdict={}",
            self.boot,
            if post { "post" } else { "pre" },
            spec.name(),
            spec.row.name(),
            spec.position,
            done.ran,
            done.witnessed,
            if pass { "PASS" } else { "FAIL" },
        ));
    }

    pub fn cells(&mut self) {
        for row in Row::ALL {
            let cell = &mut self.cells[row as usize];
            cell.gaps.sort_unstable();
            let gap = match cell.gaps[..] {
                [] => "-".to_owned(),
                [first, ..] => format!(
                    "{first}/{}/{}",
                    cell.gaps[cell.gaps.len() / 2],
                    cell.gaps[cell.gaps.len() - 1]
                ),
            };
            let [body, last, clean, dirty] = cell.cuts;
            self.lines.push(format!(
                "TQ CELL boot={} row={} {CELL} planned={} valid={} invalid={} viol={} unexpl={} last={last} body={body} clean={clean} dirty={dirty} chainA={} chainB={} mig={} same_cpu={} gap_ns={gap}",
                self.boot,
                row.name(),
                self.shape.planned(row),
                cell.valid,
                cell.invalid,
                cell.violations,
                cell.unexplained,
                cell.chains[1],
                cell.chains[2],
                cell.moved,
                cell.same_cpu,
            ));
        }
    }

    /// The last boundary and the clean end. True if both are right.
    pub fn end(&mut self, record: &Record, expected: &Expected) -> bool {
        let prior = self.prior.plan.take();
        let found = differences(record, expected, None, prior.as_ref());
        for d in &found {
            match &prior {
                Some(plan) if d.check == "boundary" => self.difference(plan.trial, Some(plan), d),
                _ => self.difference(record.trial, None, d),
            }
        }
        let good = found.is_empty() && record.present == expected.present;
        self.violated |= !found.is_empty();
        self.boundary_last = if good { "ok" } else { "bad" };
        good
    }

    pub fn stop(&mut self, trial: u32, why: Why, text: &str) {
        self.lines.push(format!(
            "TQ STOP boot={} trial={trial} why={} text={text}",
            self.boot,
            why.name()
        ));
    }
    pub fn boot(&mut self, complete: bool) {
        let verdict = match (self.violated, complete) {
            (true, _) => "FAIL",
            (false, true) => "PASS",
            (false, false) => "UNQUALIFIED",
        };
        self.lines.push(format!(
            "TQ BOOT boot={} trials={} boundary_last={} verdict={verdict}",
            self.boot, self.trials, self.boundary_last
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: Shape = Shape {
        units: 1,
        controls: 3,
    };

    /// Grade the first trial of a control line as the client saves it if all goes as planned,
    /// with what the detector finds passed through `detector`.
    fn grade(slot: u32, detector: impl Fn(&mut Vec<Difference>)) -> (Option<Why>, Vec<String>) {
        let plan = Plan::new(0x0123_4567_89ab_cdef, SHAPE, slot, 1);
        let expected = Expected::trial(&[0; PLACES], &plan);
        let mut record = Record::new(1, slot);
        record.present = expected.present;
        record.values = expected.values;
        for (i, d) in witness(&plan).iter().enumerate() {
            let at = match plan.control {
                Some(Control::K1a) => Part::S.start() + 1,
                _ => Part::Pass1.start() + plan.held.unwrap().store.place - 1 + i,
            };
            record.values[at] = d.got;
        }
        let mut report = Report::new(1, SHAPE);
        let mut found = differences(&record, &expected, Some(&plan), None);
        assert_eq!(found, witness(&plan));
        detector(&mut found);
        (report.grade(&record, expected, plan, found), report.lines)
    }

    #[test]
    fn a_control_needs_exactly_its_differences() {
        for (line, spec) in LINES.iter().enumerate() {
            for slot in (0..3).map(|i| line as u32 * SHAPE.controls + i) {
                assert_eq!(grade(slot, |_| {}), (None, vec![]));
                let count = match (spec.control, spec.position) {
                    (Control::K0, _) => 0,
                    (_, "u64") => 2,
                    _ => 1,
                };
                // A detector that is blind for one of them.
                for blind in 0..count {
                    let (why, lines) = grade(slot, |found| drop(found.remove(blind)));
                    assert_eq!(why, Some(Why::Control));
                    assert!(lines[0].ends_with("ran=1 witnessed=0 verdict=FAIL"));
                }
                // Something else is wrong as well.
                let (why, lines) = grade(slot, |found| {
                    found.push(Difference {
                        check: "late",
                        place: "L3.lo".into(),
                        got: 1,
                        want: 2,
                        class: Class::B,
                    });
                });
                assert_eq!(why, Some(Why::Violation));
                assert!(lines[0].starts_with("TQ DIFF boot=1 trial=1 row=K"));
                assert_eq!(lines.len(), 2);
            }
        }
    }
}
