#!/usr/bin/env python3
"""Write a standalone initramfs (gzip newc cpio) from an offline arm64 root.

usage: standalone-initramfs.py <root> <release> <busybox> <out> [<client>...]

The archive holds busybox, the RP1 modules of <release> in load order, the client programs,
the ELF interpreter and shared libraries they need, /dev/console and a generated /init.
Dependencies are read with readelf (READELF, default `readelf`); no target program runs on
the host. The archive is the same for the same inputs: sorted names, owner 0:0, a fixed
modification time (SOURCE_DATE_EPOCH, default 0) and gzip without a name or time.
"""
import gzip
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys

# Load order of the stated modules; their own modules.dep dependencies come first.
MODULES = ["rp1-mailbox", "scmi-core", "scmi-module", "scmi_transport_mailbox", "clk-scmi",
           "uio", "uio_pdrv_genirq"]
PARAMETERS = {"uio_pdrv_genirq": "of_id=generic-uio"}
# glibc's search directories on Debian arm64 without ld.so.cache, in its order.
LIBRARY_DIRS = ["lib/aarch64-linux-gnu", "usr/lib/aarch64-linux-gnu", "lib", "usr/lib"]
COMPRESSED = {".xz": ["xz", "-dc"], ".zst": ["zstd", "-dcq"], ".gz": ["gzip", "-dc"]}


def module_name(path):
    name = PurePosixPath(path).name
    name = re.sub(r"\.ko(\.(xz|zst|gz))?$", "", name)
    return name.replace("-", "_")


def resolve(root, path):
    """The host file behind target path `path`, following links inside `root`."""
    parts = list(PurePosixPath(path).parts[1:])
    current = PurePosixPath("/")
    for _ in range(256):
        if not parts:
            return root / current.relative_to("/")
        part = parts.pop(0)
        if part == "..":
            current = current.parent
            continue
        candidate = current / part
        host = root / candidate.relative_to("/")
        if host.is_symlink():
            target = PurePosixPath(os.readlink(host))
            if target.is_absolute():
                current = PurePosixPath("/")
                parts = list(target.parts[1:]) + parts
            else:
                parts = list(target.parts) + parts
            continue
        current = candidate
    raise ValueError(f"too many symbolic links: {path}")


def readelf(path):
    tool = os.environ.get("READELF", "readelf")
    result = subprocess.run([tool, "-hldW", str(path)], capture_output=True, text=True,
                            env=dict(os.environ, LC_ALL="C"))
    if result.returncode:
        return None
    text = result.stdout
    machine = re.search(r"^\s*Machine:\s*(.+)$", text, re.M)
    return {
        "machine": machine.group(1).strip() if machine else "",
        "interp": re.findall(r"\[Requesting program interpreter: ([^\]]+)\]", text),
        "needed": re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", text),
        "runpath": [d for m in re.findall(r"\((?:RUNPATH|RPATH)\)\s+Library (?:runpath|rpath): \[([^\]]+)\]", text)
                    for d in m.split(":") if d],
    }


def is_elf(path):
    with open(path, "rb") as f:
        return f.read(4) == b"\x7fELF"


class Image:
    def __init__(self, root):
        self.root = root
        self.entries = {}  # target path -> (kind, mode, data or source)
        self.seen = set()

    def directory(self, path):
        path = PurePosixPath(path)
        for parent in reversed([path, *path.parents]):
            name = str(parent).lstrip("/")
            if name and name != ".":
                kind = self.entries.get(name, ("dir",))[0]
                if kind != "dir":
                    raise ValueError(f"{name} is both a file and a directory")
                self.entries[name] = ("dir", 0o755, None)

    def file(self, path, source=None, data=None, mode=None):
        name = str(PurePosixPath(path)).lstrip("/")
        if source is not None:
            data = source.read_bytes()
            if mode is None:
                mode = 0o755 if source.stat().st_mode & 0o111 else 0o644
        old = self.entries.get(name)
        if old is not None and (old[0] != "file" or old[2] != data):
            raise ValueError(f"two different files for {name}")
        self.directory(PurePosixPath(name).parent)
        self.entries[name] = ("file", mode, data)

    def node(self, path, mode, major, minor):
        name = str(PurePosixPath(path)).lstrip("/")
        self.directory(PurePosixPath(name).parent)
        self.entries[name] = ("char", mode, (major, minor))

    def program(self, path, source):
        """Add an ELF program or library at target `path` and everything it needs."""
        self.file(path, source=source)
        if not is_elf(source):
            return
        info = readelf(source)
        if info is None:
            raise ValueError(f"readelf cannot read {source}")
        if info["machine"] != "AArch64":
            raise ValueError(f"{path} is not an AArch64 ELF ({info['machine']})")
        for interp in info["interp"]:
            self.dependency(interp)
        origin = str(PurePosixPath("/", path).parent)
        dirs = [d.replace("$ORIGIN", origin).replace("${ORIGIN}", origin) for d in info["runpath"]]
        for needed in info["needed"]:
            if "/" in needed:
                self.dependency(needed)
                continue
            for d in [*dirs, *("/" + d for d in LIBRARY_DIRS)]:
                candidate = str(PurePosixPath(d, needed))
                host = resolve(self.root, candidate)
                if host.is_file():
                    lib = readelf(host)
                    if lib is not None and lib["machine"] == "AArch64":
                        self.dependency(candidate)
                        break
            else:
                raise ValueError(f"{path} needs {needed}, which is not in ROOTFS")

    def dependency(self, path):
        # The image has no links between directories, so `..` is resolved by name.
        path = os.path.normpath(path)
        if path in self.seen:
            return
        self.seen.add(path)
        host = resolve(self.root, path)
        if not host.is_file():
            raise ValueError(f"missing in ROOTFS: {path}")
        self.program(path, host)

    def cpio(self, mtime):
        def header(ino, mode, nlink, size, name, rdev=(0, 0)):
            fields = [ino, mode, 0, 0, nlink, mtime, size, 0, 0, rdev[0], rdev[1], len(name) + 1, 0]
            raw = b"070701" + b"".join(b"%08X" % f for f in fields) + name.encode() + b"\0"
            return raw + b"\0" * (-len(raw) % 4)

        out = bytearray()
        for ino, name in enumerate(sorted(self.entries), start=1):
            kind, mode, data = self.entries[name]
            if kind == "dir":
                out += header(ino, 0o040000 | mode, 2, 0, name)
            elif kind == "char":
                out += header(ino, 0o020000 | mode, 1, 0, name, data)
            else:
                out += header(ino, 0o100000 | mode, 1, len(data), name)
                out += data + b"\0" * (-len(data) % 4)
        out += header(0, 0, 1, 0, "TRAILER!!!")
        return bytes(out)


def modules(root, release):
    base = f"/lib/modules/{release}"
    dep_file = resolve(root, f"{base}/modules.dep")
    if not dep_file.is_file():
        raise ValueError(f"missing {base}/modules.dep (run depmod for {release})")
    deps, paths = {}, {}
    for line in dep_file.read_text().splitlines():
        if ":" not in line:
            continue
        path, rest = line.split(":", 1)
        paths[module_name(path)] = path
        deps[path] = rest.split()
    builtin = set()
    builtin_file = resolve(root, f"{base}/modules.builtin")
    if builtin_file.is_file():
        builtin = {module_name(line) for line in builtin_file.read_text().split()}
    order, loaded = [], set()

    def visit(path):
        if path in loaded:
            return
        loaded.add(path)
        # modules.dep lists the deepest dependency last; load it first.
        for dep in reversed(deps.get(path, [])):
            visit(dep)
        order.append(path)

    skipped = []
    for name in MODULES:
        key = name.replace("-", "_")
        if key in paths:
            visit(paths[key])
        elif key in builtin:
            skipped.append(name)
        else:
            raise ValueError(f"module {name} is neither in modules.dep nor in modules.builtin of {release}")
    return base, order, skipped


def init_script(loads, skipped):
    lines = [
        "#!/bin/busybox sh",
        "# Generated by build-standalone-initramfs.sh: RP1 modules in load order, then a console shell.",
        "/bin/busybox --install -s /bin",
        "export PATH=/bin:/usr/local/bin",
        "mount -t proc proc /proc",
        "mount -t sysfs sysfs /sys",
        "mount -t devtmpfs devtmpfs /dev",
        "echo RP1_INITRAMFS_START",
        *(f"# {name} is built into the kernel" for name in skipped),
        "failed=",
    ]
    for path, name, params in loads:
        args = f" {params}" if params else ""
        lines.append(f"insmod {path}{args} || {{ failed=\"$failed {name}\"; echo \"RP1_INITRAMFS_INSMOD_FAIL {name}\"; }}")
    lines += [
        'echo "RP1_INITRAMFS_MODULES ${failed:-ok}"',
        "echo RP1_INITRAMFS_SHELL",
        "exec /bin/sh",
    ]
    return ("\n".join(lines) + "\n").encode()


def decompress(source):
    for suffix, command in COMPRESSED.items():
        if source.name.endswith(".ko" + suffix):
            return subprocess.run([*command, str(source)], capture_output=True, check=True).stdout
    return source.read_bytes()


def main(root, release, busybox, out, *clients):
    root = Path(root)
    image = Image(root)
    for d in ["proc", "sys", "dev", "tmp", "usr/local/bin"]:
        image.directory(d)
    image.node("dev/console", 0o600, 5, 1)
    source = resolve(root, busybox)
    if not source.is_file():
        raise ValueError(f"missing in ROOTFS: {busybox}")
    image.program("/bin/busybox", source)
    for client in map(Path, clients):
        name = client.name
        dest = f"/usr/local/libexec/rp1-lab/{name}" if name == "linux-status" else f"/usr/local/bin/{name}"
        image.program(dest, client)
    base, order, skipped = modules(root, release)
    loads = []
    for path in order:
        source = resolve(root, f"{base}/{path}")
        if not source.is_file():
            raise ValueError(f"missing module file {path}")
        target = re.sub(r"\.ko\.(xz|zst|gz)$", ".ko", f"{base}/{path}")
        image.file(target, data=decompress(source), mode=0o644)
        name = re.sub(r"\.ko(\.(xz|zst|gz))?$", "", PurePosixPath(path).name)
        loads.append((target, name, PARAMETERS.get(name, "")))
    image.file("/init", data=init_script(loads, skipped), mode=0o755)
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH", "0"))
    data = gzip.compress(image.cpio(mtime), compresslevel=9, mtime=0)
    Path(out).write_bytes(data)
    for path, name, params in loads:
        print(f"module {name}: {path}{' ' + params if params else ''}")
    for name in skipped:
        print(f"module {name}: built into the kernel")


if __name__ == "__main__":
    try:
        if len(sys.argv) < 5:
            raise ValueError(__doc__.strip().splitlines()[2])
        main(*sys.argv[1:])
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
