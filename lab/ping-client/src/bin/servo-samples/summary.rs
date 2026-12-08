//! The summary line of a run of servo samples.
use std::{collections::BTreeSet, fmt};

/// Time (1 MHz timer ticks), position (an `i32`), duty (PWM ticks), overrun count.
pub type Sample = [u32; 4];

/// At most this many distinct values of a field are listed.
const LISTED: usize = 16;

#[derive(Debug, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub wanted: usize,
    pub lost: u64,
    pub errors: u32,
    /// Smallest and largest step of the sample time, in timer ticks.
    pub dt: Option<(u32, u32)>,
    /// Ticks from the first sample to the last.
    pub span: Option<u32>,
    pub positions: BTreeSet<i32>,
    pub duties: BTreeSet<u32>,
    pub overruns: Option<(u32, u32)>,
    /// Samples whose duty is not the magnitude of their position (the outputs' relation while
    /// the position is within the PWM cycle), and the first such (position, duty) pair.
    pub duty_mismatches: usize,
    pub first_mismatch: Option<(i32, u32)>,
}

impl Summary {
    pub fn new(samples: &[Sample], wanted: usize, lost: u64, errors: u32) -> Self {
        let steps: Vec<u32> = samples
            .windows(2)
            .map(|pair| pair[1][0].wrapping_sub(pair[0][0]))
            .collect();
        let mut mismatches = samples
            .iter()
            .map(|s| (s[1] as i32, s[2]))
            .filter(|(position, duty)| position.unsigned_abs() != *duty);
        let first_mismatch = mismatches.next();
        Self {
            n: samples.len(),
            wanted,
            lost,
            errors,
            dt: steps
                .iter()
                .min()
                .zip(steps.iter().max())
                .map(|(a, b)| (*a, *b)),
            span: (samples.len() > 1).then(|| steps.iter().fold(0u32, |a, b| a.wrapping_add(*b))),
            positions: samples.iter().map(|s| s[1] as i32).collect(),
            duties: samples.iter().map(|s| s[2]).collect(),
            overruns: samples
                .first()
                .zip(samples.last())
                .map(|(a, b)| (a[3], b[3])),
            duty_mismatches: first_mismatch.map_or(0, |_| 1 + mismatches.count()),
            first_mismatch,
        }
    }

    /// Every wanted sample arrived and the ring reported neither a loss nor an error.
    pub fn passed(&self) -> bool {
        self.n >= self.wanted && self.lost == 0 && self.errors == 0
    }
}

fn list<T: fmt::Display>(values: &BTreeSet<T>) -> String {
    let mut text: Vec<String> = values
        .iter()
        .take(LISTED)
        .map(ToString::to_string)
        .collect();
    if values.len() > LISTED {
        text.push("...".into());
    }
    if text.is_empty() {
        "-".into()
    } else {
        text.join(",")
    }
}

fn or_dash<T: fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "-".into(), |v| v.to_string())
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SERVO_SAMPLES n={} wanted={} lost={} errors={} dt_min={} dt_max={} span={} \
             positions={} positions_distinct={} duties={} duties_distinct={} overruns_first={} \
             overruns_last={} duty_mismatches={} first_mismatch={} result={}",
            self.n,
            self.wanted,
            self.lost,
            self.errors,
            or_dash(self.dt.map(|d| d.0)),
            or_dash(self.dt.map(|d| d.1)),
            or_dash(self.span),
            list(&self.positions),
            self.positions.len(),
            list(&self.duties),
            self.duties.len(),
            or_dash(self.overruns.map(|o| o.0)),
            or_dash(self.overruns.map(|o| o.1)),
            self.duty_mismatches,
            or_dash(self.first_mismatch.map(|(p, d)| format!("{p}/{d}"))),
            if self.passed() { "PASS" } else { "FAIL" },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: u32, steps: &[u32], position: i32, duty: u32) -> Vec<Sample> {
        let mut t = start;
        let mut out = vec![[t, position as u32, duty, 0]];
        for step in steps {
            t = t.wrapping_add(*step);
            out.push([t, position as u32, duty, 0]);
        }
        out
    }

    #[test]
    fn first_run_safety_shape() {
        // HW 2026-12-08, servo-skeleton --features safety: first steps 995 then 1000.
        let samples = run(28_205_970, &[995, 1000, 1000], -1, 1);
        let summary = Summary::new(&samples, 4, 0, 0);
        assert_eq!(
            summary.to_string(),
            "SERVO_SAMPLES n=4 wanted=4 lost=0 errors=0 dt_min=995 dt_max=1000 span=2995 \
             positions=-1 positions_distinct=1 duties=1 duties_distinct=1 overruns_first=0 \
             overruns_last=0 duty_mismatches=0 first_mismatch=- result=PASS"
        );
    }

    #[test]
    fn duty_is_checked_per_sample() {
        // The same value sets as (0, 0), (1, 1), but every pair breaks the relation.
        let samples = [[0, 0, 1, 0], [1000, 1, 0, 0]];
        let summary = Summary::new(&samples, 2, 0, 0);
        assert_eq!(
            (summary.duty_mismatches, summary.first_mismatch),
            (2, Some((0, 1)))
        );
        let samples = [[0, 0, 0, 0], [1000, 1, 1, 0], [2000, -1i32 as u32, 1, 0]];
        assert_eq!(Summary::new(&samples, 3, 0, 0).duty_mismatches, 0);
    }

    #[test]
    fn the_time_wraps() {
        let summary = Summary::new(&run(u32::MAX - 500, &[1000, 1000], 0, 0), 3, 0, 0);
        assert_eq!(summary.dt, Some((1000, 1000)));
        assert_eq!(summary.span, Some(2000));
    }

    #[test]
    fn loss_errors_and_short_runs_fail() {
        let samples = run(0, &[1000], 0, 0);
        assert!(Summary::new(&samples, 2, 0, 0).passed());
        assert!(!Summary::new(&samples, 2, 3, 0).passed());
        assert!(!Summary::new(&samples, 2, 0, 1).passed());
        assert!(!Summary::new(&samples, 3, 0, 0).passed());
    }

    #[test]
    fn an_empty_run_prints_dashes() {
        let text = Summary::new(&[], 1000, 0, 0).to_string();
        assert!(text.contains("dt_min=- dt_max=- span=- positions=- "));
        assert!(text.ends_with("result=FAIL"));
    }

    #[test]
    fn long_value_lists_are_cut() {
        let samples: Vec<Sample> = (0..20).map(|i| [i * 1000, i, i, 0]).collect();
        let text = Summary::new(&samples, 20, 0, 0).to_string();
        assert!(text.contains(",15,... positions_distinct=20 "));
    }
}
