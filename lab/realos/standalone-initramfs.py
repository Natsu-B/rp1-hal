#!/usr/bin/env python3
"""Write a standalone initramfs (gzip newc cpio) from an offline arm64 root.

usage: standalone-initramfs.py <root> <release or ""> <busybox> <out> [<client>...]

The archive holds busybox, the RP1 modules of <release> in load order, the client programs,
the ELF interpreter and shared libraries they need, /dev/console and a generated /init.
An empty <release> selects the only release with updates/rp1-hal in the root. Every path in
the root is resolved as the target would, with absolute links rebased into the root.

Dependencies are read with readelf (READELF, default `readelf`); no target program runs on
the host. A library is looked up in the needing object's DT_RUNPATH, then in the directories
of the root's etc/ld.so.conf (and its includes), then in the loader's default directories,
and placed at the same path in the image. The image has no ld.so.cache, so a library found
only through ld.so.conf outside the default directories is refused, as is DT_RPATH (not
modelled). Every program and library must be a little-endian ELF64 AArch64 file.

The archive is the same for the same inputs: sorted names, owner 0:0, a fixed modification
time (SOURCE_DATE_EPOCH, default 0) and gzip without a name or time.
"""
import glob
import gzip
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess
import sys

# Load order of the stated modules; their own modules.dep dependencies come first.
MODULES = ["rp1-mailbox", "scmi-core", "scmi-module", "scmi_transport_mailbox", "clk-scmi",
           "uio", "uio_pdrv_genirq"]
# Keyed by the normalized module name (`-` as `_`), as modprobe matches names.
PARAMETERS = {"uio_pdrv_genirq": "of_id=generic-uio"}
# glibc's search directories on Debian arm64 without ld.so.cache, in its order.
LIBRARY_DIRS = ["/lib/aarch64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/lib", "/usr/lib"]
# Compression by magic bytes, not by file name.
COMPRESSED = [(b"\xfd7zXZ\x00", ["xz", "-dc"]), (b"\x28\xb5\x2f\xfd", ["zstd", "-dcq"]),
              (b"\x1f\x8b", ["gzip", "-dc"])]
MODULE_SUFFIX = re.compile(r"\.ko(\.(xz|zst|gz))?$")
RELEASE = re.compile(r"[A-Za-z0-9._+-]+")


def module_name(path):
    return MODULE_SUFFIX.sub("", PurePosixPath(path).name).replace("-", "_")


def canonical(path, what):
    """`path` if it is relative, without empty, `.` or `..` components; refuse it otherwise."""
    parts = path.split("/")
    if not path or path.startswith("/") or any(p in ("", ".", "..") for p in parts):
        raise ValueError(f"{what} is not a canonical relative path: {path!r}")
    return path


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

    def header(key):
        found = re.search(rf"^\s*{key}:\s*(.+)$", text, re.M)
        return found.group(1).strip() if found else ""

    def paths(tag, kind):
        return [d for m in re.findall(rf"\({tag}\)\s+Library {kind}: \[([^\]]+)\]", text)
                for d in m.split(":") if d]

    return {
        "compatible": (header("Class") == "ELF64" and "little endian" in header("Data")
                       and header("Machine") == "AArch64"),
        "kind": f"{header('Class')}, {header('Data')}, {header('Machine')}",
        "interp": re.findall(r"\[Requesting program interpreter: ([^\]]+)\]", text),
        "needed": re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", text),
        "runpath": paths("RUNPATH", "runpath"),
        "rpath": paths("RPATH", "rpath"),
    }


def ld_so_conf(root):
    """Directories of the root's etc/ld.so.conf and its includes, in order."""
    dirs, seen = [], set()

    def read(path, depth):
        host = resolve(root, path)
        if depth > 8 or host in seen or not host.is_file():
            return
        seen.add(host)
        for line in host.read_text().splitlines():
            line = line.split("#", 1)[0].strip()
            if line.startswith("include") and line[7:8].isspace():
                for pattern in line[7:].split():
                    if not pattern.startswith("/"):
                        pattern = str(PurePosixPath(path).parent / pattern)
                    parent = PurePosixPath(pattern).parent
                    host_parent = resolve(root, str(parent))
                    for match in sorted(glob.glob(glob.escape(str(host_parent)) + "/" + PurePosixPath(pattern).name)):
                        read(str(parent / Path(match).name), depth + 1)
            else:
                dirs.extend(d for d in re.split(r"[:,\s]+", line) if d.startswith("/"))

    read("/etc/ld.so.conf", 0)
    return [os.path.normpath(d) for d in dirs]


def is_elf(path):
    with open(path, "rb") as f:
        return f.read(4) == b"\x7fELF"


class Image:
    def __init__(self, root):
        self.root = root
        self.entries = {}  # target path -> (kind, mode, data or source)
        self.seen = set()
        self.conf = ld_so_conf(root)

    def directory(self, path):
        path = PurePosixPath(path)
        for parent in reversed([path, *path.parents]):
            name = str(parent).lstrip("/")
            if name and name != ".":
                canonical(name, "archive member")
                kind = self.entries.get(name, ("dir",))[0]
                if kind != "dir":
                    raise ValueError(f"{name} is both a file and a directory")
                self.entries[name] = ("dir", 0o755, None)

    def file(self, path, source=None, data=None, mode=None):
        name = canonical(str(path).lstrip("/"), "archive member")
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
        name = canonical(str(path).lstrip("/"), "archive member")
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
        if not info["compatible"]:
            raise ValueError(f"{path} is not a little-endian ELF64 AArch64 file ({info['kind']})")
        if info["rpath"]:
            raise ValueError(f"{path} has DT_RPATH, which this helper does not support; use DT_RUNPATH")
        for interp in info["interp"]:
            self.dependency(interp)
        origin = str(PurePosixPath("/", path).parent)
        # DT_RUNPATH applies to this object's own dependencies only.
        runpath = [os.path.normpath(d.replace("${ORIGIN}", origin).replace("$ORIGIN", origin))
                   for d in info["runpath"]]
        for needed in info["needed"]:
            if "/" in needed:
                self.dependency(needed)
                continue
            for d in [*runpath, *self.conf, *LIBRARY_DIRS]:
                candidate = str(PurePosixPath(d, needed))
                host = resolve(self.root, candidate)
                if host.is_file():
                    lib = readelf(host)
                    if lib is not None and lib["compatible"]:
                        break
            else:
                raise ValueError(f"{path} needs {needed}, which is not in ROOTFS")
            if d not in runpath and d not in LIBRARY_DIRS:
                raise ValueError(
                    f"{path} needs {needed} from {d}, a directory of etc/ld.so.conf; the image has no "
                    "ld.so.cache, so its loader does not search there. Install the library in a "
                    f"default directory ({', '.join(LIBRARY_DIRS)}) or use DT_RUNPATH")
            self.dependency(candidate)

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
            encoded = os.fsencode(name) + b"\0"
            fields = [ino, mode, 0, 0, nlink, mtime, size, 0, 0, rdev[0], rdev[1], len(encoded), 0]
            if any(not 0 <= f < 1 << 32 for f in fields):
                raise ValueError(f"cpio header field out of range for {name}")
            raw = b"070701" + b"".join(b"%08X" % f for f in fields) + encoded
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


def find_release(root, release):
    if not release:
        modules_dir = resolve(root, "/lib/modules")
        names = sorted(e.name for e in modules_dir.iterdir()) if modules_dir.is_dir() else []
        prepared = [n for n in names if RELEASE.fullmatch(n) and n not in (".", "..")
                    and resolve(root, f"/lib/modules/{n}/updates/rp1-hal").is_dir()]
        if len(prepared) != 1:
            raise ValueError("expected one prepared kernel release in ROOTFS; set KERNEL_RELEASE")
        release = prepared[0]
    if not RELEASE.fullmatch(release) or release in (".", ".."):
        raise ValueError(f"invalid kernel release {release!r}")
    return release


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
        for p in [path, *rest.split()]:
            canonical(p, "modules.dep entry")
            if not MODULE_SUFFIX.search(p):
                raise ValueError(f"modules.dep entry is not a module: {p!r}")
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
        # Every value is a shell literal.
        path, name = shlex.quote(path), shlex.quote(name)
        args = f" {shlex.quote(params)}" if params else ""
        lines.append(f"insmod {path}{args} || {{ failed=\"$failed \"{name}; echo RP1_INITRAMFS_INSMOD_FAIL {name}; }}")
    lines += [
        'echo "RP1_INITRAMFS_MODULES ${failed:-ok}"',
        "echo RP1_INITRAMFS_SHELL",
        "exec /bin/sh",
    ]
    return ("\n".join(lines) + "\n").encode()


def decompress(source, path):
    data = source.read_bytes()
    for magic, command in COMPRESSED:
        if data.startswith(magic):
            data = subprocess.run(command, input=data, capture_output=True, check=True).stdout
            break
    if not data.startswith(b"\x7fELF"):
        raise ValueError(f"module {path} is not an ELF file after decompression")
    return data


def main(root, release, busybox, out, *clients):
    root = Path(root)
    release = find_release(root, release)
    mtime = os.environ.get("SOURCE_DATE_EPOCH", "0")
    if not mtime.isdigit() or int(mtime) >= 1 << 32:
        raise ValueError(f"SOURCE_DATE_EPOCH must be an integer in 0..{(1 << 32) - 1}")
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
        target = MODULE_SUFFIX.sub(".ko", f"{base}/{path}")
        image.file(target, data=decompress(source, path), mode=0o644)
        name = MODULE_SUFFIX.sub("", PurePosixPath(path).name)
        loads.append((target, name, PARAMETERS.get(module_name(path), "")))
    image.file("/init", data=init_script(loads, skipped), mode=0o755)
    data = gzip.compress(image.cpio(int(mtime)), compresslevel=9, mtime=0)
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
