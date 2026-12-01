"""Every crate whose PIO programs read STATUS must configure the comparator.

`PIOBuilder::build` refuses a program that reads STATUS without `mov_status`, but only at run
time, on hardware. This scan catches a crate that never calls it. It works per crate, so a crate
with one configured builder and one forgotten builder still passes; the build error names the
latter on its first run.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
# A string literal of `mov <dest>, [~|!|::]status` in pio_asm! or a .pio source.
READS_STATUS = re.compile(r"""["\s]mov\s+[a-z]+\s*,\s*(?:~|!|::)?\s*status\b""", re.IGNORECASE)


def crates():
    for manifest in sorted(ROOT.glob("*/Cargo.toml")) + sorted(ROOT.glob("*/*/Cargo.toml")):
        if "target" in manifest.parts:
            continue
        yield manifest.parent


def sources(crate):
    for path in sorted(crate.rglob("*")):
        if path.suffix in (".rs", ".pio") and "target" not in path.relative_to(crate).parts:
            yield path


class MovStatusUsers(unittest.TestCase):
    def test_crates_that_read_status_configure_it(self):
        readers = []
        for crate in crates():
            texts = {path: path.read_text(errors="replace") for path in sources(crate)}
            reading = [path for path, text in texts.items() if READS_STATUS.search(text)]
            if not reading:
                continue
            readers.append(crate.name)
            configured = any(".mov_status(" in text for text in texts.values())
            self.assertTrue(configured, f"{crate.relative_to(ROOT)} reads STATUS in "
                            f"{[str(p.relative_to(ROOT)) for p in reading]} without mov_status")
        self.assertIn("pio-dma-parity", readers)
        self.assertIn("rp1-hal", readers)

    def test_docs_examples_that_read_status_configure_it(self):
        for page in sorted((ROOT / "docs").glob("*.md")):
            for block in re.findall(r"```rust[^\n]*\n(.*?)```", page.read_text(), re.S):
                if READS_STATUS.search(block):
                    self.assertIn(".mov_status(", block, f"{page.name} example")

    def test_the_pattern_matches_the_assembler_spellings(self):
        for line in ['"mov y, status",', '"mov x, ~status"', '"mov isr, ::status"']:
            self.assertTrue(READS_STATUS.search(line), line)
        self.assertFalse(READS_STATUS.search('"mov x, osr"'))


if __name__ == "__main__":
    unittest.main()
