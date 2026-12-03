#!/usr/bin/env python3
"""Measure what removing `link_wake = "legacy"` (NOTE v2) does to each image that uses it.

  legacy-sizes.py --work DIR [--only MANIFEST]... [--json FILE]

Builds every image of IMAGES twice from a copy of HEAD in DIR: as committed, and with the
minimal edits of `migrate_manifest` / `migrate_source`. Nothing in the repository changes, and
the trial images were never run. An image that does not build keeps the linker's overflow or
the compiler's first error in the table; it is not replaced by an estimate. Exits 1 if an image
could not be measured, which is the case today. DSRAM is the statics and the larger declared stack.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import NamedTuple

REPO = Path(__file__).resolve().parent.parent
LEGACY = re.compile(r'^link_wake = "legacy"\n', re.M)
CAPACITY = {"image": 49152, "isram": 8192, "dsram": 8192}


class Image(NamedTuple):
    manifest: str
    package: str
    args: tuple = ()
    # An image that already exists with the same endpoints on the v3 link. Without one the
    # legacy image is migrated.
    v3_args: tuple = None


def features(*names):
    return ("--features", ",".join(names))


def shm_firmware(*names):
    args = ("--no-default-features", *(features(*names) if names else ()))
    return Image("lab/shm-firmware/Cargo.toml", "shm-firmware", args)


SMALL = ("--profile", "dma-irq-lab")
IMAGES = [
    Image("lab/dma-irq-default/Cargo.toml", "dma-irq-default"),
    Image("lab/dma-irq-default/proc0.toml", "dma-irq-default", features("proc0")),
    Image("lab/dma-irq-parity/Cargo.toml", "dma-irq-parity", SMALL),
    Image("lab/dma-irq-parity/proc0.toml", "dma-irq-parity", SMALL + features("proc0")),
    Image("lab/irq-proof/Cargo.toml", "irq-proof"),
    Image("lab/ping-firmware/profiles/legacy.toml", "ping-firmware", features("legacy"), ()),
    Image(
        "lab/ping-firmware/profiles/legacy.toml",
        "ping-firmware",
        features("legacy", "ping-test"),
        (),
    ),
    Image(
        "lab/ping-firmware/profiles/poll.toml",
        "ping-firmware",
        features("ping-poll"),
        features("baseline-poll"),
    ),
    Image("lab/pio-dma-parity/Cargo.toml", "pio-dma-parity"),
    Image("lab/pio-dma-parity/Cargo.toml", "pio-dma-parity", features("tx-probe")),
    Image("lab/pio-dma-parity/Cargo.toml", "pio-dma-parity", features("tx-campaign")),
    Image("lab/pio-irq-parity/Cargo.toml", "pio-irq-parity"),
    Image("lab/pio-irq-parity/proc0.toml", "pio-irq-parity", features("proc0")),
    Image("lab/pio-parity/Cargo.toml", "pio-parity"),
    Image("lab/pio-parity/motion.toml", "pio-parity", features("motion")),
    Image("lab/pio-parity/motion-pwm.toml", "pio-parity", features("motion-pwm")),
    Image("lab/pio-sm-parity/Cargo.toml", "pio-sm-parity"),
    Image("lab/shm-firmware/Cargo.toml", "shm-firmware"),
    shm_firmware(),
    shm_firmware("i2c"),
    shm_firmware("adc"),
    shm_firmware("spi"),
    shm_firmware("sram-profile"),
    shm_firmware("dma"),
    Image("lab/uart-parity/instances/uart0.toml", "uart-parity", features("uart0")),
]


def legacy_manifests(repo):
    """The tracked firmware manifests that select the legacy link."""
    files = subprocess.run(
        ["git", "-C", repo, "ls-files", "*.toml"], check=True, capture_output=True, text=True
    ).stdout.split()
    return sorted(f for f in files if LEGACY.search((Path(repo) / f).read_text()))


def section(text, name):
    """Start and end of the body of table `name`, None without it."""
    header = re.search(rf"^\[{re.escape(name)}\]\n", text, re.M)
    if not header:
        return None
    following = re.search(r"^\[", text[header.end() :], re.M)
    end = header.end() + following.start() if following else len(text)
    return header.end(), end


def add_key(text, table, line):
    """Put `line` first in `table`; keep a table that already sets the key."""
    span = section(text, table)
    if span is None:
        raise ValueError(f"no table {table}")
    key = line.split(" = ")[0]
    if re.search(rf"^{key} = ", text[slice(*span)], re.M):
        return text
    return text[: span[0]] + line + "\n" + text[span[0] :]


def migrate_manifest(text):
    """The least a legacy declaration needs to build on the v3 link."""
    text, removed = LEGACY.subn("", text)
    if removed != 1:
        raise ValueError("expected one legacy declaration")
    used = {int(n) for n in re.findall(r"\b(\d+)\b", " ".join(re.findall(r"[\[{].*[\]}]", text)))}
    used |= {int(n) for n in re.findall(r"^doorbell = (\d+)", text, re.M)}
    pin = next(n for n in (26, 27, 25, 24) if n not in used)
    text = add_key(text, "package.metadata.rp1", f"startup_doorbell = {pin}")
    if "host_irq = true" not in text:
        core = re.search(r'^core = "(proc[01])"', text, re.M)[1]
        text = add_key(text, f"package.metadata.rp1.{core}", "host_irq = true")
    # The startup owner waits in every build, not only in those with the feature.
    gated = r'^wait_timer = \{ alarm = "(\w+)", feature = "\w+" \}'
    text = re.sub(gated, r'wait_timer = "\1"', text, count=1, flags=re.M)
    # A legacy ring without `notify` is polled; the v3 default is the interrupt.
    parts = re.split(r"^(?=\[\[package\.metadata\.rp1\.shm\]\]\n)", text, flags=re.M)
    for i, part in enumerate(parts):
        if '\nkind = "ring"\n' in part and not re.search(r"^notify = ", part, re.M):
            parts[i] = part.replace('kind = "ring"\n', 'kind = "ring"\nnotify = "poll"\n', 1)
    text = "".join(parts)
    proc0 = section(text, "package.metadata.rp1.proc0")
    if not re.search(r"^wait_timer = ", text[slice(*proc0)], re.M):
        # The alarm the legacy startup used for its 10 ms recheck.
        body = re.sub(
            r'^timer = \["(ALARM\d)"\]', r'wait_timer = "\1"', text[slice(*proc0)], flags=re.M
        )
        text = text[: proc0[0]] + body + text[proc0[1] :]
    return text


def migrate_crate(text):
    """The link-wake feature of rp1-rt in the firmware crate's dependencies."""
    plain = 'rp1-rt = { path = "../../rp1-rt" }'
    if plain in text:
        return text.replace(plain, plain[:-2] + ', features = ["link-wake"] }')
    if "link-wake" in text:
        return text
    return re.sub(r"(rp1-rt = \{.*features = \[)", r'\1"link-wake", ', text)


ENABLE = (
    "rp1::link::enable_on_request(&mut {pcie}, &mut p.irq.IO_BANK0, "
    "rp1_hal::fugit::ExtU32::secs(10))"
)


def migrate_source(text):
    """Start the link on its startup doorbell instead of polling the request word."""
    text = re.sub(
        r"rp1::link::enable\(&mut sys\.pcie, &mut p\.TIMER_ALARM\d, &mut p\.irq\.TIMER_\d\)",
        ENABLE.format(pcie="sys.pcie"),
        text,
    )
    # shm-firmware: the probe of the window before startup exists on the legacy link only.
    probe = text.find("        if !probed && link_read(link::SHM_REQUEST) == 2 {")
    enable = text.find("        if !attempted && link_read(link::SHM_REQUEST) == 1 {")
    if 0 <= probe < enable:
        text = text[:probe] + text[enable:]
        # `enable_on_request` waits for the startup doorbell itself; the v2 request word is gone.
        text = text.replace(
            "        if !attempted && link_read(link::SHM_REQUEST) == 1 {",
            "        if !attempted {",
        )
        text = text.replace(
            "(!probed && request == 2) || (!attempted && request == 1)", "!attempted"
        )
        text = text.replace("        let request = link_read(link::SHM_REQUEST);\n", "")
        text = text.replace("rp1::link::try_enable(&mut pcie)", ENABLE.format(pcie="pcie"))
        text = text.replace("fn main0(mut core: Proc0, p:", "fn main0(mut core: Proc0, mut p:")
    return text


def parse_check(output):
    """The sizes `cargo rp1 check` printed."""
    m = re.search(r"image (\d+)/49152 B, ISRAM (\d+)/8192 B, DSRAM (\d+)/8192 B", output)
    return dict(zip(CAPACITY, map(int, m.groups()))) if m else None


def parse_failure(output):
    """Why an image has no size: what it overflows, or the first error."""
    overflow = re.findall(
        r"section '(\S+)' will not fit in region '(\w+)': overflowed by (\d+) bytes", output
    )
    if overflow:
        # The linker reports each section; the last of a region is its whole overflow.
        worst = {}
        for _, region, n in overflow:
            worst[region] = max(worst.get(region, 0), int(n))
        return "overflow " + ", ".join(f"{r} +{n} B" for r, n in worst.items())
    declaration = re.search(r"on an `Err` value: (.*)", output)
    if declaration:
        return f"declaration refused: {declaration[1]}"
    budget = re.search(r"(?:error: )?((?:ISRAM|DSRAM|shared SRAM)[^\n]*exceed\w*[^\n]*)", output)
    if budget:
        return budget[1].strip()
    error = re.search(r"^error(?:\[E\d+\])?: (.*)$", output, re.M)
    errors = len(re.findall(r"^error(?:\[E\d+\])?: ", output, re.M))
    return f"not built ({errors} errors): {error[1]}" if error else "failed without an error"


def parse_stack(output):
    """The static platform stack bound, `UNKNOWN` and why if the image cannot be analyzed."""
    m = re.search(r"stack_static=(?:PASS|FAIL)\b.* s_plat=(\d+)", output)
    if m:
        return int(m[1])
    reason = re.search(r"stack_static=FAIL reason=(.*)", output)
    return f"UNKNOWN ({reason[1].strip() if reason else 'stack-paths failed'})"


def is_migrated(image):
    return image.v3_args is None


def row(image, before, after):
    """One table row. `before` / `after` are sizes or the reason there are none."""
    basis = "migrated" if is_migrated(image) else "another image"
    cells = [image.manifest, " ".join(image.args) or "-", basis]
    for sizes in (before, after):
        if isinstance(sizes, str):
            cells += [sizes, "-", "-", "-"]
        else:
            cells += [sizes[k] for k in CAPACITY] + [sizes["stack"]]
    if isinstance(before, str) or isinstance(after, str):
        cells += ["-", "-"]
    else:
        # Another image differs in more than the link: no cost of the migration.
        form = "{:+d}" if is_migrated(image) else "({:+d})"
        cells += [form.format(after[k] - before[k]) for k in ("image", "isram")]
    if isinstance(after, str):
        cells.append("-")
    else:
        cells.append(" / ".join(str(CAPACITY[k] - after[k]) for k in CAPACITY))
    return "| " + " | ".join(map(str, cells)) + " |"


def summary(results):
    """The range of the migration's cost, over the migrated images only."""
    cost = [
        after["image"] - before["image"]
        for image, before, after in results
        if is_migrated(image) and not isinstance(before, str) and not isinstance(after, str)
    ]
    if not cost:
        return "no migrated image was measured"
    return (
        f"{len(cost)} migrated images measured: image {min(cost):+d}..{max(cost):+d} B. "
        "Rows of another image are not part of the range."
    )


HEADER = """\
| manifest | build | v3 from | legacy image | ISRAM | DSRAM | S_plat | v3 image | ISRAM | DSRAM | S_plat \
| Δ image | Δ ISRAM | left image / ISRAM / DSRAM |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"""


def build(work, package, args):
    def cargo(*command):
        done = subprocess.run(["cargo", *command], cwd=work, capture_output=True, text=True)
        return done.returncode, done.stdout + done.stderr

    profile = () if "--profile" in args else ("--release",)
    code, output = cargo(
        *("rp1", "build", "--locked", "-p", package),
        *("--target", "thumbv7m-none-eabi", *profile, *args),
    )
    if code:
        sys.stderr.write(output)
        return parse_failure(output)
    # Cargo reads a relative target directory from its cwd, `work`; the ELF path must not.
    target = work.resolve() / os.environ.get("CARGO_TARGET_DIR", "target")
    directory = args[args.index("--profile") + 1] if "--profile" in args else "release"
    elf = target / "thumbv7m-none-eabi" / directory / package
    code, output = cargo("rp1", "check", str(elf))
    sizes = parse_check(output)
    if code or sizes is None:
        sys.stderr.write(output)
        return f"check failed: {output.strip().splitlines()[-1]}"
    bound = cargo("run", "--locked", "-q", "-p", "stack-paths", "--", str(elf))
    sizes["stack"] = parse_stack(bound[1])
    return sizes


class Edits:
    """Rewrites files of the work copy and restores them."""

    def __init__(self):
        self.original = {}

    def apply(self, path, edit):
        text = path.read_text()
        self.original.setdefault(path, text)
        path.write_text(edit(text))

    def restore(self):
        for path, text in self.original.items():
            path.write_text(text)
        self.original.clear()


def measure_v3(work, image):
    if image.v3_args is not None:
        return build(work, image.package, image.v3_args)
    edits = Edits()
    try:
        crate = work / "lab" / image.package
        edits.apply(work / image.manifest, migrate_manifest)
        edits.apply(crate / "Cargo.toml", migrate_crate)
        for source in crate.glob("src/**/*.rs"):
            edits.apply(source, migrate_source)
        return build(work, image.package, image.args)
    finally:
        edits.restore()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--work", type=Path, required=True, help="empty directory for the copy")
    parser.add_argument("--only", action="append", help="only images of these manifests")
    parser.add_argument("--json", type=Path, help="also write the numbers here")
    args = parser.parse_args()
    if args.only and not set(args.only) <= {image.manifest for image in IMAGES}:
        sys.exit("--only names no legacy manifest")
    args.work.mkdir(parents=True, exist_ok=True)
    if any(args.work.iterdir()):
        sys.exit(f"{args.work} is not empty")
    # A clone, so the NOTE records a commit as in a normal build.
    subprocess.run(["git", "clone", "-q", "--shared", REPO, args.work], check=True)
    # The clone is what is measured; local edits of the worktree do not count.
    missing = set(legacy_manifests(args.work)) ^ {image.manifest for image in IMAGES}
    if missing:
        sys.exit(f"IMAGES and the tracked legacy manifests differ: {sorted(missing)}")

    print(HEADER, flush=True)
    results = []
    for image in IMAGES:
        if args.only and image.manifest not in args.only:
            continue
        before = build(args.work, image.package, image.args)
        after = measure_v3(args.work, image)
        print(row(image, before, after), flush=True)
        results.append((image, before, after))
        if args.json:
            rows = [{"image": i._asdict(), "legacy": b, "v3": a} for i, b, a in results]
            args.json.write_text(json.dumps(rows, indent=1) + "\n")
    print(f"\n{summary(results)}")
    sys.exit(any(isinstance(size, str) for _, *sizes in results for size in sizes))


if __name__ == "__main__":
    main()
