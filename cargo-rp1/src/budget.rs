//! Size limits of one image, from a table of `budgets.toml`.
use crate::{Report, Result};
use rp1_build::metadata::peripheral_id;
use rp1_proto::note::ownership_kind;
use std::{collections::BTreeSet, path::Path};

#[derive(Debug, PartialEq, Eq)]
pub struct Budget {
    pub image: u64,
    pub isram: u64,
    /// The blocks the image owns, by ID. A smaller image without its drivers is not this image.
    pub blocks: BTreeSet<u16>,
}

impl Budget {
    /// Read the `[name]` table. A missing table is an error, so a renamed image stays gated.
    pub fn read(path: &Path, name: &str) -> Result<Self> {
        Self::parse(&std::fs::read_to_string(path)?, name)
    }

    fn parse(text: &str, name: &str) -> Result<Self> {
        let file: toml::Table = text.parse()?;
        let table = file
            .get(name)
            .and_then(toml::Value::as_table)
            .ok_or_else(|| format!("no size budget for {name}"))?;
        let limit = |key: &str| -> Result<u64> {
            let value = table.get(key).and_then(toml::Value::as_integer);
            let value = value.ok_or_else(|| format!("{name}: {key} must be an integer"))?;
            Ok(u64::try_from(value)?)
        };
        if let Some(key) = table
            .keys()
            .find(|k| !matches!(&***k, "image" | "isram" | "owns"))
        {
            return Err(format!("{name}: unknown size budget {key}").into());
        }
        let owns = table.get("owns").and_then(toml::Value::as_array);
        let owns = owns.ok_or_else(|| format!("{name}: owns must list the owned blocks"))?;
        let block = |value: &toml::Value| -> Result<u16> {
            let block = value.as_str().ok_or("owns takes block names")?;
            match peripheral_id(block)? {
                (ownership_kind::BLOCK, id) => Ok(id),
                _ => Err(format!("{name}: {block} is not a block").into()),
            }
        };
        Ok(Self {
            image: limit("image")?,
            isram: limit("isram")?,
            blocks: owns.iter().map(block).collect::<Result<_>>()?,
        })
    }

    /// `Ok` carries the room left in each limit.
    pub fn check(&self, report: &Report) -> Result<String> {
        let mut line = String::from("STATIC: size budget");
        let mut over = Vec::new();
        if report.blocks != self.blocks {
            over.push(format!(
                "NOTE owns blocks {:?}, expected {:?}",
                report.blocks, self.blocks
            ));
        }
        for (what, used, limit) in [
            ("image", report.image_bytes, self.image),
            ("ISRAM", report.isram_bytes, self.isram),
        ] {
            match limit.checked_sub(used) {
                Some(room) => line += &format!(" {what} {used}/{limit} B ({room} left)"),
                None => over.push(format!("{what} {used} B exceeds its {limit} B size budget")),
            }
        }
        if over.is_empty() {
            Ok(line)
        } else {
            Err(over.join("; ").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(image_bytes: u64, isram_bytes: u64) -> Report {
        Report {
            image_bytes,
            isram_bytes,
            dsram_bytes: 0,
            exclusive_instructions: 0,
            link_irq: false,
            note_version: 3,
            source: [0; 20],
            blocks: [0, 48, 66].into(),
        }
    }

    #[test]
    fn limits_are_inclusive_and_both_checked() {
        let budget = Budget {
            image: 1256,
            isram: 356,
            blocks: [0, 48, 66].into(),
        };
        assert!(budget.check(&report(1256, 356)).is_ok());
        for (image, isram, what) in [(1257, 356, "image"), (1256, 357, "ISRAM")] {
            let error = budget.check(&report(image, isram)).unwrap_err().to_string();
            assert!(error.starts_with(what) && !error.contains(';'), "{error}");
        }
        let both = budget.check(&report(1300, 400)).unwrap_err().to_string();
        assert!(both.contains("image 1300 B") && both.contains("ISRAM 400 B"));
    }

    #[test]
    fn the_image_must_own_exactly_the_listed_blocks() {
        let parse = |owns| Budget::parse(&format!("[fw]\nimage=9\nisram=9\nowns={owns}"), "fw");
        assert!(
            parse("['UART0', 'PWM0', 'PIO']")
                .unwrap()
                .check(&report(1, 1))
                .is_ok()
        );
        for other in ["['UART0']", "['UART0', 'PWM0', 'PIO', 'ADC']"] {
            let error = parse(other).unwrap().check(&report(1, 1)).unwrap_err();
            assert!(error.to_string().starts_with("NOTE owns"), "{error}");
        }
        for bad in ["['TIMER.ALARM0']", "['pwm0']", "[1]", "'PWM0'"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_budget_names_every_limit() {
        let parse = |text| Budget::parse(text, "fw");
        assert_eq!(
            parse("[fw]\nimage = 10\nisram = 2\nowns = ['UART0']").unwrap(),
            Budget {
                image: 10,
                isram: 2,
                blocks: [0].into(),
            }
        );
        for bad in [
            "",
            "[other]\nimage = 10\nisram = 2\nowns = []",
            "[fw]\nimage = 10\nowns = []",
            "[fw]\nimage = 10\nisram = 2",
            "[fw]\nimage = -1\nisram = 2\nowns = []",
            "[fw]\nimage = '10'\nisram = 2\nowns = []",
            "[fw]\nimage = 10\nisram = 2\nowns = []\nisrma = 3",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
