//! Thumb-2 mnemonics as GNU objdump prints them: a base instruction and an optional condition.
//!
//! Inside an IT block and on conditional branches objdump appends the condition to the
//! mnemonic (`bicne`, `bfieq`, `blne`, `bhi`). Both readers of the disassembly, the register
//! propagation and the ISRAM call graph, decode a mnemonic here, so they cannot disagree on
//! which instruction a spelling is.

/// The condition suffixes. `al` is not listed: objdump does not print it, and an instruction
/// spelled with it is decoded as unknown.
const CONDITIONS: [&str; 16] = [
    "eq", "ne", "cs", "hs", "cc", "lo", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le",
];

/// ARMv7-M Thumb-2 base mnemonics (UAL, without condition and width suffix) apart from the IT
/// family. No base followed by a condition spells another base; a test checks this.
const BASES: &[&str] = &[
    // Branches and calls.
    "b", "bl", "blx", "bx", "cbz", "cbnz", "tbb", "tbh", //
    // Data processing.
    "adc", "adcs", "add", "adds", "addw", "adr", "and", "ands", "asr", "asrs", "bfc", "bfi", "bic",
    "bics", "clz", "cmn", "cmp", "eor", "eors", "lsl", "lsls", "lsr", "lsrs", "mla", "mls", "mov",
    "movs", "movt", "movw", "mul", "muls", "mvn", "mvns", "neg", "negs", "orn", "orns", "orr",
    "orrs", "rbit", "rev", "rev16", "revsh", "ror", "rors", "rrx", "rrxs", "rsb", "rsbs", "sbc",
    "sbcs", "sbfx", "sdiv", "smlal", "smull", "ssat", "sub", "subs", "subw", "sxtab", "sxtah",
    "sxtb", "sxth", "teq", "tst", "ubfx", "udiv", "umlal", "umull", "usat", "uxtab", "uxtah",
    "uxtb", "uxth", //
    // Loads and stores.
    "ldm", "ldmdb", "ldmea", "ldmfd", "ldmia", "ldr", "ldrb", "ldrbt", "ldrd", "ldrex", "ldrexb",
    "ldrexd", "ldrexh", "ldrh", "ldrht", "ldrsb", "ldrsbt", "ldrsh", "ldrsht", "ldrt", "pld",
    "pli", "pop", "push", "stm", "stmdb", "stmea", "stmfd", "stmia", "str", "strb", "strbt",
    "strd", "strex", "strexb", "strexd", "strexh", "strh", "strht", "strt", //
    // System.
    "bkpt", "clrex", "cpsid", "cpsie", "dbg", "dmb", "dsb", "isb", "mrs", "msr", "nop", "sev",
    "svc", "udf", "wfe", "wfi", "yield",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mnemonic<'a> {
    /// The instruction without its condition and width suffix: `bic` for `bicne`, `b` for
    /// `bhi.n`. An unknown mnemonic is kept as printed (without the width suffix).
    pub base: &'a str,
    /// The condition, `None` for an unconditional or unknown instruction.
    pub condition: Option<&'a str>,
}

impl Mnemonic<'_> {
    pub fn is_conditional(&self) -> bool {
        self.condition.is_some()
    }

    /// A branch or call that names its target: `b`, `bl`, `cbz`, `cbnz` and `blx <label>`
    /// (the register form of `blx` names none; objdump then prints no `<label>`).
    pub fn is_direct_branch(&self) -> bool {
        matches!(self.base, "b" | "bl" | "blx" | "cbz" | "cbnz")
    }
}

/// `it`, `itt`, `ite`, ... `itttt`: the IT instruction with up to three more slots.
pub fn is_it(op: &str) -> bool {
    op.strip_prefix("it")
        .is_some_and(|slots| slots.len() <= 3 && slots.bytes().all(|b| b == b't' || b == b'e'))
}

/// Whether `op` is an instruction this table knows, with or without a condition and width.
pub fn is_known(op: &str) -> bool {
    let base = decode(op).base;
    BASES.contains(&base) || is_it(base)
}

/// Decodes `op` as objdump prints it, with or without a `.w`/`.n` width suffix.
pub fn decode(op: &str) -> Mnemonic<'_> {
    let op = op.split('.').next().unwrap_or(op);
    if BASES.contains(&op) || is_it(op) {
        return Mnemonic {
            base: op,
            condition: None,
        };
    }
    for condition in CONDITIONS {
        if let Some(base) = op.strip_suffix(condition)
            && BASES.contains(&base)
        {
            return Mnemonic {
                base,
                condition: Some(condition),
            };
        }
    }
    Mnemonic {
        base: op,
        condition: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_base_and_condition_decodes_to_itself() {
        for base in BASES {
            assert_eq!(
                decode(base),
                Mnemonic {
                    base,
                    condition: None
                },
                "{base}"
            );
            for condition in CONDITIONS {
                let op = format!("{base}{condition}");
                let decoded = decode(&op);
                assert_eq!(
                    (decoded.base, decoded.condition),
                    (*base, Some(condition)),
                    "{op}"
                );
            }
        }
    }

    #[test]
    fn spellings_that_look_like_another_instruction() {
        for (op, base, condition) in [
            ("bicne", "bic", Some("ne")),
            ("bics", "bics", None),
            ("bfieq", "bfi", Some("eq")),
            ("bfc", "bfc", None),
            ("bls", "b", Some("ls")),
            ("blt", "b", Some("lt")),
            ("ble", "b", Some("le")),
            ("blne", "bl", Some("ne")),
            ("blxeq", "blx", Some("eq")),
            ("bxne", "bx", Some("ne")),
            ("bhi.n", "b", Some("hi")),
            ("b.w", "b", None),
            ("ldrhs", "ldr", Some("hs")),
            ("ldrhhs.w", "ldrh", Some("hs")),
            ("teq", "teq", None),
            ("smlal", "smlal", None),
            ("popne", "pop", Some("ne")),
            ("tbbne", "tbb", Some("ne")),
            ("itte", "itte", None),
            ("bkpt", "bkpt", None),
            ("vmov", "vmov", None),
            ("bal", "bal", None),
        ] {
            assert_eq!(decode(op), Mnemonic { base, condition }, "{op}");
        }
        assert!(decode("blne").is_direct_branch());
        assert!(!decode("bicne").is_direct_branch());
        assert!(!decode("bfi").is_direct_branch());
        assert!(!decode("bkpt").is_direct_branch());
        assert!(!decode("bx").is_direct_branch());
    }
}
