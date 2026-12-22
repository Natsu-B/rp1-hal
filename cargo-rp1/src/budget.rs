//! Size limits of one image, from a table of `budgets.toml`.
use crate::{Report, Result};
use rp1_build::metadata::peripheral_id;
use rp1_proto::note::ownership_kind;
use std::{collections::BTreeSet, path::Path};

/// What every budgeted image must keep free: its limits may not be raised beyond this. The
/// floors are decisions, not measurements: the design sets those of the image and ISRAM for the
/// complete servo product, and they are applied to every budgeted image.
struct Room {
    key: &'static str,
    size: u64,
    floor: u64,
}
impl Room {
    fn check_limit(&self, limit: u64) -> Result<()> {
        let max = self.size - self.floor;
        if limit > max {
            return Err(format!(
                "{} {limit} B exceeds {max} B, the size less the room every image keeps",
                self.key,
            )
            .into());
        }
        Ok(())
    }
}

const ROOM: [Room; 4] = [
    Room {
        key: "image",
        size: crate::memory::IMAGE_BYTES,
        floor: 8_192,
    },
    Room {
        key: "isram",
        size: crate::memory::ISRAM_BYTES,
        floor: 1_024,
    },
    // Statics and the larger declared stack of one core. Not in the design: the floor is chosen
    // by analogy with ISRAM.
    Room {
        key: "dsram",
        size: crate::memory::DSRAM_BYTES,
        floor: 1_024,
    },
    // Declared regions. The next wire is planned to place them at 0x200, below the SCMI shmem.
    Room {
        key: "link_page",
        size: rp1_build::metadata::SCMI_OFFSET as u64 - 0x200,
        floor: 0,
    },
];

#[derive(Debug, PartialEq, Eq)]
pub struct Budget {
    /// Identity of the product declaration in the NOTE's FIRMWARE record.
    pub package: String,
    pub declaration_sha256: String,
    /// The limits of [`ROOM`], in its order.
    pub limits: [u64; ROOM.len()],
    /// The blocks the image owns, by ID. A smaller image without its drivers is not this image.
    pub blocks: BTreeSet<u16>,
    /// Recorded count of direct calls from resident code to code that is not resident
    /// (`resident_calls`). Printed next to the measured count; a higher count is a warning.
    pub resident_calls: Option<u64>,
    /// Recorded count of functions that are not resident and that resident code reaches
    /// through any number of direct calls (`resident_reach`). Printed and warned about like
    /// `resident_calls`: the count differs between images (7 to 20 over the CI images), so one
    /// gate for every image does not exist.
    pub resident_reach: Option<u64>,
    /// The most hot exits of each kind the image may have (`hot_exits`, `hot_indirect`,
    /// `hot_candidates`, `handlers_outside_isram`; [`crate::hot_exits::Limits`]). Unlike the
    /// resident counts they are limits: a higher count fails. Once one is given, a kind without
    /// a key may have none.
    pub hot: crate::hot_exits::Limits,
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
        let limit = |room: &Room| -> Result<u64> {
            let key = room.key;
            let value = table.get(key).and_then(toml::Value::as_integer);
            let value = value.ok_or_else(|| format!("{name}: {key} must be an integer"))?;
            let value = u64::try_from(value)?;
            room.check_limit(value)
                .map_err(|error| format!("{name}: {error}"))?;
            Ok(value)
        };
        if let Some(key) = table.keys().find(|k| {
            ![
                "package",
                "declaration_sha256",
                "owns",
                "resident_calls",
                "resident_reach",
            ]
            .contains(&k.as_str())
                && !crate::hot_exits::Limits::KEYS.contains(&k.as_str())
                && !ROOM.iter().any(|room| room.key == *k)
        }) {
            return Err(format!("{name}: unknown size budget {key}").into());
        }
        let package = table
            .get("package")
            .and_then(toml::Value::as_str)
            .filter(|package| !package.is_empty())
            .ok_or_else(|| format!("{name}: package must name the firmware package"))?;
        let declaration_sha256 = table
            .get("declaration_sha256")
            .and_then(toml::Value::as_str)
            .filter(|sha| {
                sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .ok_or_else(|| format!("{name}: declaration_sha256 must be 64 lowercase hex digits"))?;
        let owns = table.get("owns").and_then(toml::Value::as_array);
        let owns = owns.ok_or_else(|| format!("{name}: owns must list the owned blocks"))?;
        let block = |value: &toml::Value| -> Result<u16> {
            let block = value.as_str().ok_or("owns takes block names")?;
            match peripheral_id(block)? {
                (ownership_kind::BLOCK, id) => Ok(id),
                _ => Err(format!("{name}: {block} is not a block").into()),
            }
        };
        let mut limits = [0; ROOM.len()];
        for (value, room) in limits.iter_mut().zip(&ROOM) {
            *value = limit(room)?;
        }
        let count = |key: &str| -> Result<Option<u64>> {
            match table.get(key) {
                None => Ok(None),
                Some(value) => {
                    let value = value.as_integer();
                    let value = value.ok_or_else(|| format!("{name}: {key} must be an integer"))?;
                    Ok(Some(u64::try_from(value)?))
                }
            }
        };
        let mut hot = crate::hot_exits::Limits::default();
        for (limit, key) in hot.0.iter_mut().zip(crate::hot_exits::Limits::KEYS) {
            *limit = count(key)?;
        }
        Ok(Self {
            package: package.to_owned(),
            declaration_sha256: declaration_sha256.to_owned(),
            limits,
            blocks: owns.iter().map(block).collect::<Result<_>>()?,
            resident_calls: count("resident_calls")?,
            resident_reach: count("resident_reach")?,
            hot,
        })
    }

    /// `Ok` carries the room left in each limit.
    pub fn check(&self, report: &Report) -> Result<String> {
        let mut line = String::from("STATIC: size budget");
        let mut over = Vec::new();
        if report.package != self.package {
            over.push(format!(
                "NOTE names package {}, expected {}",
                report.package, self.package
            ));
        }
        let digest = rp1boot::hex(&report.declaration_sha256);
        if digest != self.declaration_sha256 {
            over.push(format!(
                "NOTE declaration SHA-256 {digest}, expected {}",
                self.declaration_sha256
            ));
        }
        if report.blocks != self.blocks {
            over.push(format!(
                "NOTE owns blocks {:?}, expected {:?}",
                report.blocks, self.blocks
            ));
        }
        let used = [
            report.image_bytes,
            report.isram_bytes,
            report.dsram_and_stack(),
            report.link_page_bytes,
        ];
        for ((room, used), limit) in ROOM.iter().zip(used).zip(self.limits) {
            room.check_limit(limit)?;
            let what = room.key;
            match limit.checked_sub(used) {
                Some(room) => line += &format!(" {what} {used}/{limit} B ({room} left)"),
                None => over.push(format!("{what} {used} B exceeds its {limit} B size budget")),
            }
        }
        let hot = self.hot.counts(&report.hot_exits);
        for &(i, count, max) in &hot {
            if count as u64 > max {
                let key = crate::hot_exits::Limits::KEYS[i];
                over.push(format!("{key} {count} exceeds its limit {max}"));
            }
        }
        if over.is_empty() {
            for (i, count, max) in hot {
                let key = crate::hot_exits::Limits::KEYS[i];
                line += &format!(" {key} {count} (limit {max})");
            }
            if let (Some(baseline), Some(resident)) = (self.resident_calls, &report.resident) {
                let calls = resident.calls_out.len() as u64;
                line += &format!(" resident_calls {calls} (baseline {baseline})");
                if calls > baseline {
                    line += &format!(
                        "\nwarning: {calls} direct calls from resident code to code that is not resident, above the recorded {baseline}"
                    );
                }
            }
            if let (Some(baseline), Some(resident)) = (self.resident_reach, &report.resident) {
                let reach = resident.reached.len() as u64;
                line += &format!(" resident_reach {reach} (baseline {baseline})");
                if reach > baseline {
                    line += &format!(
                        "\nwarning: resident code reaches {reach} functions that are not resident, above the recorded {baseline}"
                    );
                }
            }
            Ok(line)
        } else {
            Err(over.join("; ").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Image, ISRAM, DSRAM statics and link page; the stacks take 2,816 and 2,048 bytes.
    fn report(used: [u64; 4]) -> Report {
        Report {
            image_bytes: used[0],
            isram_bytes: used[1],
            dsram_bytes: used[2],
            stack_bytes: [2816, 2048],
            link_page_bytes: used[3],
            exclusive_instructions: 0,
            link_irq: false,
            note_version: 0x104,
            package: "fixture".into(),
            declaration_sha256: [0; 32],
            source: [0; 20],
            blocks: [0, 48, 66].into(),
            resident: None,
            services: None,
            hot_exits: Default::default(),
        }
    }
    const LIMITS: &str = "image=1256\nisram=356\ndsram=3072\nlink_page=512\n";
    const OWNS: &str = "owns=['UART0', 'PWM0', 'PIO']";

    fn parse(table: &str) -> Result<Budget> {
        Budget::parse(
            &format!(
                "[fw]\npackage='fixture'\ndeclaration_sha256='{}'\n{table}",
                "0".repeat(64)
            ),
            "fw",
        )
    }

    #[test]
    fn limits_are_inclusive_and_all_checked() {
        let budget = parse(&format!("{LIMITS}{OWNS}")).unwrap();
        // The larger stack counts, not the sum.
        let fits = [1256, 356, 3072 - 2816, 512];
        let line = budget.check(&report(fits)).unwrap();
        assert!(line.contains("dsram 3072/3072 B (0 left)"), "{line}");
        for (n, room) in ROOM.iter().enumerate() {
            let mut used = fits;
            used[n] += 1;
            let error = budget.check(&report(used)).unwrap_err().to_string();
            assert!(
                error.starts_with(room.key) && !error.contains(';'),
                "{error}"
            );
        }
        let all = budget.check(&report(fits.map(|used| used + 300)));
        let all = all.unwrap_err().to_string();
        assert!(
            ROOM.iter()
                .all(|room| all.contains(&format!("{} ", room.key))),
            "{all}"
        );
        assert!(all.contains("image 1556 B exceeds its 1256 B size budget"));
    }

    #[test]
    fn a_mutated_budget_still_reserves_the_required_room() {
        let mut budget = parse(&format!("{LIMITS}{OWNS}")).unwrap();
        budget.limits[0] = 49_152;
        let error = budget
            .check(&report([49_152, 356, 3072 - 2816, 512]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("image 49152 B exceeds 40960 B"), "{error}");
    }

    #[test]
    fn a_limit_leaves_the_room_every_image_keeps() {
        // Written out: raising one of these is a decision, not a budget update.
        let max = [40_960, 7_168, 7_168, 5_568];
        let table = |limits: [u64; 4]| -> String {
            let lines = ROOM.iter().zip(limits);
            lines
                .map(|(room, n)| format!("{}={n}\n", room.key))
                .collect()
        };
        let budget = parse(&(table(max) + OWNS)).unwrap();
        assert!(
            budget
                .check(&report([40_960, 7_168, 7_168 - 2816, 5_568]))
                .is_ok()
        );
        for (n, room) in ROOM.iter().enumerate() {
            let mut limits = max;
            limits[n] += 1;
            let error = parse(&(table(limits) + OWNS)).unwrap_err().to_string();
            assert!(error.starts_with(&format!("fw: {} ", room.key)), "{error}");
        }
    }

    /// The repository's own budgets keep the room.
    #[test]
    fn the_committed_budgets_are_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../budgets.toml");
        let text = std::fs::read_to_string(path).unwrap();
        let file: toml::Table = text.parse().unwrap();
        assert!(!file.is_empty());
        for name in file.keys() {
            Budget::parse(&text, name).unwrap();
        }
    }

    #[test]
    fn the_image_must_own_exactly_the_listed_blocks() {
        let parse = |owns| parse(&format!("{LIMITS}owns={owns}"));
        let small = report([1, 1, 1, 1]);
        assert!(
            parse("['UART0', 'PWM0', 'PIO']")
                .unwrap()
                .check(&small)
                .is_ok()
        );
        for other in ["['UART0']", "['UART0', 'PWM0', 'PIO', 'ADC']"] {
            let error = parse(other).unwrap().check(&small).unwrap_err();
            assert!(error.to_string().starts_with("NOTE owns"), "{error}");
        }
        for bad in ["['TIMER.ALARM0']", "['pwm0']", "[1]", "'PWM0'"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    /// The recorded resident count is printed next to the measured one and a higher count only
    /// warns: it is a baseline, not a limit.
    #[test]
    fn the_resident_baseline_is_printed_and_never_fails() {
        let budget = parse(&format!("{LIMITS}{OWNS}\nresident_calls=2")).unwrap();
        assert_eq!(budget.resident_calls, Some(2));
        let with_calls = |n: usize| Report {
            resident: Some(crate::Resident {
                functions: ["handler".to_string()].into(),
                calls_out: (0..n)
                    .map(|i| ("handler".to_string(), format!("f{i}")))
                    .collect(),
                reached: Default::default(),
                safety_path: None,
            }),
            ..report([1, 1, 1, 1])
        };
        let line = budget.check(&with_calls(2)).unwrap();
        assert!(line.ends_with(" resident_calls 2 (baseline 2)"), "{line}");
        let reach = parse(&format!("{LIMITS}{OWNS}\nresident_reach=1")).unwrap();
        let mut report = with_calls(1);
        report.resident.as_mut().unwrap().reached = ["f0".to_string()].into();
        let line = reach.check(&report).unwrap();
        assert!(line.ends_with(" resident_reach 1 (baseline 1)"), "{line}");
        report
            .resident
            .as_mut()
            .unwrap()
            .reached
            .insert("f1".to_string());
        let line = reach.check(&report).unwrap();
        assert!(
            line.contains("\nwarning: resident code reaches 2 functions"),
            "{line}"
        );
        let line = budget.check(&with_calls(3)).unwrap();
        assert!(line.contains("\nwarning: 3 direct calls"), "{line}");
        assert!(parse(&format!("{LIMITS}{OWNS}\nresident_calls='2'")).is_err());
        let line = parse(&format!("{LIMITS}{OWNS}"))
            .unwrap()
            .check(&with_calls(3))
            .unwrap();
        assert!(!line.contains("resident"), "{line}");
    }

    /// `hot_exits` is a limit: the count is printed next to it and a higher count fails, with
    /// the other limits still reported. Without the key nothing is checked.
    #[test]
    fn hot_exits_above_the_limit_fail() {
        let with_hot = |n: u32| Report {
            hot_exits: crate::hot_exits::HotExits {
                direct: (0..n)
                    .map(|site| crate::hot_exits::HotExit {
                        function: "serve".into(),
                        via: None,
                        site,
                        callee: Some("relay".into()),
                        context: crate::hot_exits::Context::Loop(0),
                    })
                    .collect(),
                ..Default::default()
            },
            ..report([1, 1, 1, 1])
        };
        let budget = parse(&format!("{LIMITS}{OWNS}\nhot_exits=1")).unwrap();
        assert_eq!(
            budget.hot,
            crate::hot_exits::Limits([Some(1), None, None, None])
        );
        let line = budget.check(&with_hot(1)).unwrap();
        assert!(
            line.ends_with(
                " hot_exits 1 (limit 1) hot_indirect 0 (limit 0) hot_candidates 0 (limit 0) \
                 handlers_outside_isram 0 (limit 0)"
            ),
            "{line}"
        );
        let error = budget.check(&with_hot(2)).unwrap_err().to_string();
        assert_eq!(error, "hot_exits 2 exceeds its limit 1");
        let mut over = with_hot(2);
        over.image_bytes = 2000;
        let error = budget.check(&over).unwrap_err().to_string();
        assert!(
            error.contains("image 2000 B") && error.contains("hot_exits 2"),
            "{error}"
        );
        let line = parse(&format!("{LIMITS}{OWNS}"))
            .unwrap()
            .check(&with_hot(5))
            .unwrap();
        assert!(!line.contains("hot_exits"), "{line}");
        // An indirect call: a row with `hot_exits = 0` alone rejects it, an explicit
        // `hot_indirect` accepts it.
        let with_indirect = Report {
            hot_exits: crate::hot_exits::HotExits {
                indirect: vec![crate::hot_exits::HotExit {
                    function: "handler".into(),
                    via: None,
                    site: 0,
                    callee: None,
                    context: crate::hot_exits::Context::Handler,
                }],
                ..Default::default()
            },
            ..report([1, 1, 1, 1])
        };
        let error = parse(&format!("{LIMITS}{OWNS}\nhot_exits=0"))
            .unwrap()
            .check(&with_indirect)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "hot_indirect 1 exceeds its limit 0");
        let line = parse(&format!("{LIMITS}{OWNS}\nhot_exits=0\nhot_indirect=1"))
            .unwrap()
            .check(&with_indirect)
            .unwrap();
        assert!(line.contains(" hot_indirect 1 (limit 1)"), "{line}");
        for bad in ["hot_exits=-1", "hot_exits='0'"] {
            assert!(parse(&format!("{LIMITS}{OWNS}\n{bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_budget_names_every_limit() {
        assert_eq!(
            parse(&format!("{LIMITS}owns=['UART0']")).unwrap(),
            Budget {
                package: "fixture".into(),
                declaration_sha256: "0".repeat(64),
                limits: [1256, 356, 3072, 512],
                blocks: [0].into(),
                resident_calls: None,
                resident_reach: None,
                hot: Default::default(),
            }
        );
        let whole = format!("{LIMITS}{OWNS}");
        assert!(Budget::parse("", "fw").is_err());
        assert!(Budget::parse(&format!("[other]\n{whole}"), "fw").is_err());
        for line in whole.lines() {
            let missing = whole.replace(line, "");
            assert!(parse(&missing).is_err(), "{missing:?}");
        }
        for bad in [
            whole.replace("image=1256", "image=-1"),
            whole.replace("image=1256", "image='10'"),
            format!("{whole}\nisrma=3"),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_budget_requires_a_package_and_a_declaration_digest() {
        let check =
            |identity: &str| Budget::parse(&format!("[fw]\n{identity}\n{LIMITS}{OWNS}"), "fw");
        assert!(check("").is_err());
        assert!(check("package='fixture'").is_err());
        assert!(check(&format!("declaration_sha256='{}'", "0".repeat(64))).is_err());
        assert!(
            check(&format!(
                "package='fixture'\ndeclaration_sha256='{}'",
                "A".repeat(64)
            ))
            .is_err()
        );
    }
}
