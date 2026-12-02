//! Command completion for one boot. Repeated commands cannot stand in for missing rows.

const REQUIRED: u16 = (1 << 9) - 1;

#[derive(Default)]
pub struct Campaign {
    seen: u16,
    passed: u16,
    invalid: bool,
    ended: bool,
}

pub struct End {
    pub rows: u32,
    pub passed: u32,
    pub result: Result<(), &'static str>,
}

impl Campaign {
    pub fn run(
        &mut self,
        row: u32,
        measure: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if self.ended {
            return Err("campaign already ended");
        }
        if !(1..=9).contains(&row) {
            self.invalid = true;
            return Err("unknown row");
        }
        let bit = 1 << (row - 1);
        if self.seen & bit != 0 {
            self.invalid = true;
            return Err("duplicate row");
        }
        self.seen |= bit;
        let result = measure();
        if result.is_ok() {
            self.passed |= bit;
        }
        result
    }

    pub fn end(&mut self, forced: bool) -> End {
        let complete = !self.ended && !self.invalid && self.passed == REQUIRED && !forced;
        self.ended = true;
        End {
            rows: self.seen.count_ones(),
            passed: self.passed.count_ones(),
            result: if complete {
                Ok(())
            } else {
                Err("incomplete campaign")
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [u32; 9] = [1, 2, 3, 4, 8, 5, 6, 7, 9];

    #[test]
    fn complete_campaign_returns_success_once() {
        let mut campaign = Campaign::default();
        for row in ORDER {
            assert_eq!(campaign.run(row, || Ok(())), Ok(()));
        }
        let end = campaign.end(false);
        assert_eq!((end.rows, end.passed, end.result), (9, 9, Ok(())));
        assert!(campaign.end(false).result.is_err());
        assert!(campaign.run(9, || panic!("row after END")).is_err());
    }

    #[test]
    fn missing_or_failed_release_cannot_be_replaced_by_dwell() {
        for omit_release in [false, true] {
            let mut campaign = Campaign::default();
            for row in ORDER {
                if row != 9 {
                    assert_eq!(campaign.run(row, || Ok(())), Ok(()));
                } else if !omit_release {
                    assert!(campaign.run(row, || Err("still forced")).is_err());
                }
            }
            let end = campaign.end(false);
            assert_eq!(
                (end.rows, end.passed),
                (if omit_release { 8 } else { 9 }, 8)
            );
            assert!(end.result.is_err());
        }
    }

    #[test]
    fn a_duplicate_or_unknown_command_invalidates_the_boot() {
        for row in [8, 10] {
            let mut campaign = Campaign::default();
            for valid in ORDER {
                assert_eq!(campaign.run(valid, || Ok(())), Ok(()));
            }
            assert!(campaign.run(row, || panic!("invalid row ran")).is_err());
            let end = campaign.end(false);
            assert_eq!((end.rows, end.passed), (9, 9));
            assert!(end.result.is_err());
        }
    }

    #[test]
    fn force_left_asserted_fails_end() {
        let mut campaign = Campaign::default();
        for row in ORDER {
            assert_eq!(campaign.run(row, || Ok(())), Ok(()));
        }
        assert!(campaign.end(true).result.is_err());
    }
}
