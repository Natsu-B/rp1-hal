//! The kernel's count of `rp1:irq` interrupts in `/proc/interrupts`: a cross-check of the
//! probe's own count. The kernel counts an interrupt only while the vector is unmasked.
use std::fs;

pub fn read() -> Result<u64, Box<dyn std::error::Error>> {
    parse(&fs::read_to_string("/proc/interrupts")?, "rp1:irq")
        .ok_or_else(|| "rp1:irq absent from /proc/interrupts".into())
}

/// The sum of the per-CPU columns of the line whose last field is `name`. The header line
/// gives the number of CPU columns, so the hardware IRQ number later on the line is not
/// added.
pub fn parse(text: &str, name: &str) -> Option<u64> {
    let mut lines = text.lines();
    let cpus = lines
        .next()?
        .split_whitespace()
        .filter(|f| f.starts_with("CPU"))
        .count();
    let line = lines.find(|line| line.split_whitespace().last() == Some(name))?;
    let counts: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(cpus)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    (counts.len() == cpus).then(|| counts.iter().sum())
}

#[cfg(test)]
mod tests {
    use super::parse;

    // HW 2026-12-08: the first run's scratch probe added the hardware IRQ number (29) to this count.
    const FIRST_RUN: &str = "           CPU0       CPU1       CPU2       CPU3\n\
        127:          1          0          0          0  rp1_irq_chip  29 Edge      rp1:irq\n";

    #[test]
    fn counts_only_the_cpu_columns() {
        assert_eq!(parse(FIRST_RUN, "rp1:irq"), Some(1));
        assert_eq!(parse(FIRST_RUN, "rp1:other"), None);
        assert_eq!(parse("CPU0\n127: x chip rp1:irq\n", "rp1:irq"), None);
    }
}
