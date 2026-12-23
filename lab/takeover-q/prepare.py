#!/usr/bin/env python3
"""Put one build's files for the bench into a new directory.

  prepare.py ELF CLIENT OUT

OUT gets takeover-q.elf (for the boot set), takeover-q-client and run-boot.sh (for the guest) and
`manifest`, the arguments that name this build: the commit, the hash of the image and the hash
of its note, which the client compares with the note of the booted firmware. SHA256SUMS covers
all four.
"""
import hashlib
from pathlib import Path
import shutil
import struct
import subprocess
import sys

HERE = Path(__file__).resolve().parent


def note(elf):
    """The descriptor of `.note.rp1` in a little-endian ELF32 file."""
    if elf[:6] != b"\x7fELF\x01\x01":
        raise ValueError("not a little-endian ELF32 file")
    offset, = struct.unpack_from("<I", elf, 32)
    size, count, names = struct.unpack_from("<HHH", elf, 46)
    sections = [struct.unpack_from("<10I", elf, offset + i * size) for i in range(count)]
    strings = sections[names][4]
    found = [elf[s[4]:s[4] + s[5]] for s in sections if elf[strings + s[0]:].startswith(b".note.rp1\0")]
    if len(found) != 1 or found[0][12:16] != b"RP1\0":
        raise ValueError("not one .note.rp1")
    return found[0][16:16 + struct.unpack_from("<I", found[0], 4)[0]]


def main(argv):
    if len(argv) != 3:
        sys.exit(__doc__.strip())
    elf, client, out = map(Path, argv)
    git = lambda *args: subprocess.run(["git", "-C", HERE, *args], check=True, capture_output=True, text=True).stdout
    if git("status", "--porcelain"):
        sys.exit("the tree has changes: the image would not be that of its commit")
    commit = git("rev-parse", "HEAD").strip()
    image = elf.read_bytes()
    description = note(image)
    if bytes.fromhex(commit) not in description:
        sys.exit(f"the image was not built at {commit}")
    out.mkdir()
    shutil.copy(elf, out / "takeover-q.elf")
    shutil.copy(client, out / "takeover-q-client")
    shutil.copy(HERE / "run-boot.sh", out)
    digest = lambda data: hashlib.sha256(data).hexdigest()
    (out / "manifest").write_text(f"--commit {commit} --image {digest(image)} --note {digest(description)}\n")
    files = sorted(p for p in out.iterdir())
    (out / "SHA256SUMS").write_text("".join(f"{digest(p.read_bytes())}  {p.name}\n" for p in files))
    print((out / "SHA256SUMS").read_text(), end="")


if __name__ == "__main__":
    main(sys.argv[1:])
