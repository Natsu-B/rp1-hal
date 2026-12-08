#!/usr/bin/env python3
"""Host tests of realos/build-standalone-initramfs.sh on a synthetic root.

The programs and libraries of the fixture are minimal ELF files (headers, program headers and
a dynamic segment; no code) that readelf reads like real ones. Set RP1_TEST_LINUX_CLIENT to a
built aarch64-unknown-linux-musl client (for example linux-app) to add it to the archive and
check that a static client pulls in nothing.
"""
import gzip
import os
from pathlib import Path
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "realos/build-standalone-initramfs.sh"
AARCH64, X86_64 = 183, 62


def elf(machine=AARCH64, interp=None, needed=(), runpath=None, rpath=None):
    """A little-endian ELF64 executable whose only content is what readelf -hld shows."""
    strtab = b"\0"
    offsets = []
    for name in [*needed, *([runpath] if runpath else []), *([rpath] if rpath else [])]:
        offsets.append(len(strtab))
        strtab += name.encode() + b"\0"
    phnum = 3 if interp else 2
    interp_off = 64 + 56 * phnum
    interp_bytes = (interp.encode() + b"\0") if interp else b""
    str_off = interp_off + len(interp_bytes)
    dyn_off = (str_off + len(strtab) + 7) & ~7
    dyn = b""
    for off in offsets[: len(needed)]:
        dyn += struct.pack("<qQ", 1, off)  # DT_NEEDED
    if runpath:
        dyn += struct.pack("<qQ", 29, offsets[len(needed)])  # DT_RUNPATH
    if rpath:
        dyn += struct.pack("<qQ", 15, offsets[-1])  # DT_RPATH
    dyn += struct.pack("<qQ", 5, str_off) + struct.pack("<qQ", 10, len(strtab))
    dyn += struct.pack("<qQ", 0, 0)
    size = dyn_off + len(dyn)
    ehdr = b"\x7fELF" + bytes([2, 1, 1, 0]) + bytes(8)
    ehdr += struct.pack("<HHIQQQIHHHHHH", 2, machine, 1, 0, 64, 0, 0, 64, 56, phnum, 64, 0, 0)
    ph = struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, size, size, 0x1000)  # PT_LOAD at 0
    if interp:
        ph += struct.pack("<IIQQQQQQ", 3, 4, interp_off, interp_off, interp_off,
                          len(interp_bytes), len(interp_bytes), 1)
    ph += struct.pack("<IIQQQQQQ", 2, 6, dyn_off, dyn_off, dyn_off, len(dyn), len(dyn), 8)
    body = ehdr + ph + interp_bytes + strtab
    return body + bytes(dyn_off - len(body)) + dyn


def elf32():
    """A little-endian ELF32 AArch64-machine header: the wrong class."""
    return b"\x7fELF" + bytes([1, 1, 1, 0]) + bytes(8) + struct.pack(
        "<HHIIIIIHHHHHH", 2, AARCH64, 1, 0, 0, 0, 0, 52, 32, 0, 40, 0, 0)


def module(name):
    return elf() + f"module {name}\n".encode()


def cpio_entries(data):
    """name -> (mode, mtime, uid, gid, rdev, content) of a newc archive."""
    entries, pos = {}, 0
    while True:
        assert data[pos:pos + 6] == b"070701", pos
        f = [int(data[pos + 6 + 8 * i:pos + 14 + 8 * i], 16) for i in range(13)]
        namesize, filesize = f[11], f[6]
        name = data[pos + 110:pos + 110 + namesize - 1].decode()
        pos = (pos + 110 + namesize + 3) & ~3
        content = data[pos:pos + filesize]
        pos = (pos + filesize + 3) & ~3
        if name == "TRAILER!!!":
            return entries
        entries[name] = (f[1], f[5], f[2], f[3], (f[9], f[10]), content)


def write(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(mode)


def fixture(work, compression="xz"):
    root = work / "root"
    release = "6.12-fixture"
    # Merged /usr: lib and bin are links into usr, as on Raspberry Pi OS trixie.
    (root / "usr/lib/aarch64-linux-gnu").mkdir(parents=True)
    (root / "usr/bin").mkdir(parents=True)
    (root / "lib").symlink_to("usr/lib")
    (root / "bin").symlink_to("usr/bin")
    gnu = root / "usr/lib/aarch64-linux-gnu"
    write(gnu / "ld-linux-aarch64.so.1", elf(), 0o755)
    (root / "usr/lib/ld-linux-aarch64.so.1").symlink_to("aarch64-linux-gnu/ld-linux-aarch64.so.1")
    write(gnu / "libc.so.6", elf(needed=["ld-linux-aarch64.so.1"]), 0o755)
    write(gnu / "libresolv.so.2", elf(needed=["libc.so.6"]), 0o755)
    # A library of the wrong architecture earlier in the search order is skipped.
    write(root / "usr/lib/x86/libextra.so.1", elf(X86_64), 0o755)
    write(root / "opt/app/lib/libextra.so.1", elf(), 0o755)
    write(root / "usr/bin/busybox", elf(interp="/lib/ld-linux-aarch64.so.1",
                                        needed=["libresolv.so.2", "libc.so.6"]), 0o755)
    modules = root / "usr/lib/modules" / release
    tool = {"xz": ["xz", "-c"], "zst": ["zstd", "-qc"], "gz": ["gzip", "-nc"]}[compression]
    dep = []
    for path, deps in [
        (f"kernel/drivers/mailbox/rp1-mailbox.ko.{compression}", []),
        (f"kernel/drivers/uio/uio_pdrv_genirq.ko.{compression}", [f"kernel/drivers/uio/uio.ko.{compression}"]),
        (f"kernel/drivers/uio/uio.ko.{compression}", []),
        ("updates/rp1-hal/scmi_transport_mailbox.ko", []),
        ("updates/rp1-hal/clk-scmi.ko", ["updates/rp1-hal/scmi-core.ko"]),
        ("updates/rp1-hal/scmi-module.ko", ["updates/rp1-hal/scmi-core.ko"]),
        ("updates/rp1-hal/scmi-core.ko", []),
        ("kernel/drivers/unused/unused.ko", []),
    ]:
        name = Path(path).name.split(".ko")[0]
        plain = module(name)
        if path.endswith(".ko"):
            write(modules / path, plain)
        else:
            packed = subprocess.run(tool, input=plain, capture_output=True, check=True).stdout
            write(modules / path, packed)
        dep.append(f"{path}: {' '.join(deps)}".rstrip())
    write(modules / "modules.dep", ("\n".join(dep) + "\n").encode())
    write(modules / "modules.builtin", b"kernel/drivers/base/firmware.ko\n")
    clients = work / "clients"
    write(clients / "linux-app", elf(), 0o755)
    write(clients / "linux-status", elf(), 0o755)
    write(clients / "helper", elf(needed=["libextra.so.1"], runpath="/usr/lib/x86:$ORIGIN/../lib",
                                  interp="/lib/ld-linux-aarch64.so.1"), 0o755)
    return root, clients, modules


def run(env, check=True):
    result = subprocess.run(["bash", str(SCRIPT)], env={**os.environ, **env},
                            capture_output=True, text=True)
    if check and result.returncode:
        raise AssertionError(result.stderr)
    return result


def main():
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        root, clients, modules = fixture(work)
        # The helper client is installed at usr/local/bin; $ORIGIN/../lib resolves to
        # usr/local/lib, so give the library there as well.
        write(root / "usr/local/lib/libextra.so.1", elf(), 0o755)
        real = os.environ.get("RP1_TEST_LINUX_CLIENT")
        if real:
            shutil.copy(real, clients / "linux-real")
        out = work / "out/initramfs.gz"
        out.parent.mkdir()
        env = {"ROOTFS": str(root), "CLIENT_BIN": str(clients), "OUT": str(out)}
        result = run(env)
        assert "module uio_pdrv_genirq: /lib/modules/6.12-fixture/kernel/drivers/uio/uio_pdrv_genirq.ko of_id=generic-uio" in result.stdout, result.stdout
        first = out.read_bytes()
        entries = cpio_entries(gzip.decompress(first))

        # Deterministic: a second build gives the same bytes, also after the inputs' times change.
        os.utime(root / "usr/bin/busybox", (1, 1))
        run(env)
        assert out.read_bytes() == first
        assert {e[1] for e in entries.values()} == {0} and {(e[2], e[3]) for e in entries.values()} == {(0, 0)}

        mode, *_ = entries["init"]
        assert mode == 0o100755
        assert entries["dev/console"][0] == 0o020600 and entries["dev/console"][4] == (5, 1)
        for d in ["proc", "sys", "dev", "tmp"]:
            assert entries[d][0] == 0o040755, d
        assert entries["bin/busybox"][5] == (root / "usr/bin/busybox").read_bytes()
        assert entries["usr/local/libexec/rp1-lab/linux-status"][0] == 0o100755
        assert "usr/local/bin/linux-app" in entries and "usr/local/bin/linux-status" not in entries
        # Interpreter at its requested path, libraries where the loader searches first.
        for lib in ["lib/ld-linux-aarch64.so.1", "lib/aarch64-linux-gnu/ld-linux-aarch64.so.1",
                    "lib/aarch64-linux-gnu/libc.so.6", "lib/aarch64-linux-gnu/libresolv.so.2",
                    "usr/local/lib/libextra.so.1"]:
            assert entries[lib][0] & 0o170000 == 0o100000, lib
        assert "usr/lib/x86/libextra.so.1" not in entries
        assert not any(name.startswith("opt/") for name in entries)
        if real:
            assert "usr/local/bin/linux-real" in entries
            assert subprocess.run(["readelf", "-d", real], capture_output=True, text=True).stdout.count("NEEDED") == 0

        # Modules: decompressed, in the stated order after their dependencies, unused ones left out.
        init = entries["init"][5].decode()
        loads = [line.split()[1] for line in init.splitlines() if line.startswith("insmod ")]
        base = "/lib/modules/6.12-fixture/"
        assert loads == [base + p for p in [
            "kernel/drivers/mailbox/rp1-mailbox.ko", "updates/rp1-hal/scmi-core.ko",
            "updates/rp1-hal/scmi-module.ko", "updates/rp1-hal/scmi_transport_mailbox.ko",
            "updates/rp1-hal/clk-scmi.ko", "kernel/drivers/uio/uio.ko",
            "kernel/drivers/uio/uio_pdrv_genirq.ko"]], loads
        assert entries[(base + "kernel/drivers/uio/uio.ko").lstrip("/")][5] == module("uio")
        assert not any("unused" in name for name in entries)
        assert "insmod /lib/modules/6.12-fixture/kernel/drivers/uio/uio_pdrv_genirq.ko of_id=generic-uio ||" in init
        for marker in ["RP1_INITRAMFS_START", "RP1_INITRAMFS_INSMOD_FAIL", "RP1_INITRAMFS_MODULES", "RP1_INITRAMFS_SHELL"]:
            assert marker in init, marker
        assert init.splitlines()[-1] == "exec /bin/sh"
        if shutil.which("cpio"):
            listed = subprocess.run(["cpio", "-it", "--quiet"], input=gzip.decompress(first),
                                    capture_output=True, check=True).stdout.decode().split()
            assert sorted(listed) == sorted(entries), "cpio disagrees with the parser"
        if shutil.which("sh"):
            subprocess.run(["sh", "-n"], input=init.encode(), check=True)

    for compression in ["zst", "gz"]:
        if compression == "zst" and not shutil.which("zstd"):
            print("skip: zstd not installed")
            continue
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            root, clients, modules = fixture(work, compression)
            (clients / "helper").unlink()
            # uio is built into this kernel: no file, no insmod; uio_pdrv_genirq has no dependency.
            (modules / f"kernel/drivers/uio/uio.ko.{compression}").unlink()
            dep = (modules / "modules.dep").read_text().replace(f" kernel/drivers/uio/uio.ko.{compression}", "")
            dep = "\n".join(line for line in dep.splitlines() if not line.startswith("kernel/drivers/uio/uio.ko"))
            (modules / "modules.dep").write_text(dep + "\n")
            (modules / "modules.builtin").write_text("kernel/drivers/uio/uio.ko\n")
            out = work / "initramfs.gz"
            run({"ROOTFS": str(root), "CLIENT_BIN": str(clients), "OUT": str(out),
                 "KERNEL_RELEASE": "6.12-fixture"})
            entries = cpio_entries(gzip.decompress(out.read_bytes()))
            init = entries["init"][5].decode()
            assert "uio.ko " not in init and "# uio is built into the kernel" in init
            assert entries["lib/modules/6.12-fixture/kernel/drivers/uio/uio_pdrv_genirq.ko"][5] == module("uio_pdrv_genirq")

    # Refusals: output inside the root, a missing module, a missing library, a wrong architecture.
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        root, clients, modules = fixture(work)
        (clients / "helper").unlink()
        env = {"ROOTFS": str(root), "CLIENT_BIN": str(clients), "KERNEL_RELEASE": "6.12-fixture"}
        r = run({**env, "OUT": str(root / "initramfs")}, check=False)
        assert r.returncode and "OUT must be outside ROOTFS" in r.stderr
        other = root / "usr/lib/modules/6.13-other/updates/rp1-hal"
        other.mkdir(parents=True)
        r = run({**env, "OUT": str(work / "x"), "KERNEL_RELEASE": ""}, check=False)
        assert r.returncode and "expected one prepared kernel release" in r.stderr
        other.rmdir()
        write(clients / "x86", elf(X86_64), 0o755)
        r = run({**env, "OUT": str(work / "x")}, check=False)
        assert r.returncode and "not a little-endian ELF64 AArch64 file" in r.stderr, r.stderr
        (clients / "x86").unlink()
        (root / "usr/lib/aarch64-linux-gnu/libresolv.so.2").unlink()
        r = run({**env, "OUT": str(work / "x")}, check=False)
        assert r.returncode and "needs libresolv.so.2" in r.stderr, r.stderr
        write(root / "usr/lib/aarch64-linux-gnu/libresolv.so.2", elf(), 0o755)
        dep = (modules / "modules.dep").read_text()
        (modules / "modules.dep").write_text("\n".join(l for l in dep.splitlines() if "clk-scmi" not in l) + "\n")
        r = run({**env, "OUT": str(work / "x")}, check=False)
        assert r.returncode and "module clk-scmi is neither" in r.stderr, r.stderr
        assert not (work / "x").exists() and not list(work.glob("x.*"))

    refusals()
    library_search()
    module_paths()
    print("standalone initramfs tests passed" + ("" if os.environ.get("RP1_TEST_LINUX_CLIENT") else
                                                 " (no RP1_TEST_LINUX_CLIENT: real client not checked)"))


def refused(env, message):
    Path(env["OUT"]).unlink(missing_ok=True)
    r = run(env, check=False)
    assert r.returncode and message in r.stderr, (message, r.stderr)
    assert not Path(env["OUT"]).exists()


def entries_of(env):
    run(env)
    return cpio_entries(gzip.decompress(Path(env["OUT"]).read_bytes()))


def refusals():
    """Class, RPATH, release, SOURCE_DATE_EPOCH; a multibyte name in the archive."""
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        root, clients, _ = fixture(work)
        (clients / "helper").unlink()
        env = {"ROOTFS": str(root), "CLIENT_BIN": str(clients), "OUT": str(work / "x")}
        write(clients / "elf32", elf32(), 0o755)
        refused(env, "is not a little-endian ELF64 AArch64 file")
        (clients / "elf32").unlink()
        write(clients / "rpath", elf(needed=["libc.so.6"], rpath="/usr/lib"), 0o755)
        refused(env, "has DT_RPATH")
        (clients / "rpath").unlink()
        write(root / "usr/lib/aarch64-linux-gnu/librpath.so.1", elf(rpath="/opt"), 0o755)
        write(clients / "uses-rpath", elf(needed=["librpath.so.1"]), 0o755)
        refused(env, "librpath.so.1 has DT_RPATH")
        (clients / "uses-rpath").unlink()
        refused({**env, "KERNEL_RELEASE": "../6.12-fixture"}, "invalid kernel release")
        for epoch in ["-1", str(1 << 32), "x"]:
            refused({**env, "SOURCE_DATE_EPOCH": epoch}, "SOURCE_DATE_EPOCH must be an integer")
        name = "linux-\u00e4\u6f22"
        write(clients / name, elf(), 0o755)
        entries = entries_of({**env, "SOURCE_DATE_EPOCH": str((1 << 32) - 1)})
        assert f"usr/local/bin/{name}" in entries
        assert {e[1] for e in entries.values()} == {(1 << 32) - 1}
        if shutil.which("cpio"):
            listed = subprocess.run(["cpio", "-it", "--quiet"], input=gzip.decompress(Path(env["OUT"]).read_bytes()),
                                    capture_output=True, check=True).stdout.decode().split("\n")
            assert f"usr/local/bin/{name}" in listed, listed


def library_search():
    """DT_RUNPATH, then ld.so.conf (with include), then the default directories."""
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        root, clients, _ = fixture(work)
        (clients / "helper").unlink()
        env = {"ROOTFS": str(root), "CLIENT_BIN": str(clients), "OUT": str(work / "x")}
        write(root / "etc/ld.so.conf", b"include /etc/ld.so.conf.d/*.conf\n")
        write(root / "etc/ld.so.conf.d/aarch64.conf", b"# multiarch\n/usr/lib/aarch64-linux-gnu\n")
        write(root / "etc/ld.so.conf.d/00-local.conf", b"/usr/local/lib\n")
        # Competing candidates in default directories: the first default directory wins.
        write(root / "usr/lib/libdup.so.1", elf(), 0o755)
        write(root / "usr/lib/aarch64-linux-gnu/libdup.so.1", elf(needed=["libc.so.6"]), 0o755)
        write(clients / "dup", elf(needed=["libdup.so.1"]), 0o755)
        entries = entries_of(env)
        assert "usr/lib/aarch64-linux-gnu/libdup.so.1" in entries and "usr/lib/libdup.so.1" not in entries
        # A library only in an ld.so.conf directory outside the defaults is refused.
        write(root / "usr/local/lib/libconf.so.1", elf(), 0o755)
        write(clients / "conf", elf(needed=["libconf.so.1"]), 0o755)
        refused(env, "needs libconf.so.1 from /usr/local/lib, a directory of etc/ld.so.conf")
        (clients / "conf").unlink()
        # ld.so.conf directories come before the defaults, in include order: a competing copy in
        # the first one (00-local.conf) is refused too.
        write(root / "usr/local/lib/libdup.so.1", elf(), 0o755)
        refused(env, "needs libdup.so.1 from /usr/local/lib")
        # DT_RUNPATH comes first and reaches the image the same way; a wrong-class copy is skipped.
        write(root / "opt/x/libdup.so.1", elf32(), 0o755)
        write(root / "opt/y/libdup.so.1", elf(), 0o755)
        write(clients / "dup", elf(needed=["libdup.so.1"], runpath="/opt/x:/opt/y"), 0o755)
        entries = entries_of(env)
        assert "opt/y/libdup.so.1" in entries and "opt/x/libdup.so.1" not in entries
        assert "usr/lib/aarch64-linux-gnu/libdup.so.1" not in entries


def module_paths():
    """Absolute merged-/usr links, canonical modules.dep paths, quoting, names, magic bytes."""
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        root, clients, modules = fixture(work)
        (clients / "helper").unlink()
        # Absolute links resolve inside the root, never on the host.
        (root / "lib").unlink()
        (root / "lib").symlink_to("/usr/lib")
        env = {"ROOTFS": str(root), "CLIENT_BIN": str(clients), "OUT": str(work / "x")}
        dep = (modules / "modules.dep").read_text()
        # Hyphenated driver spelling, a misnamed compressed file, a plain file named .ko.xz,
        # and a dependency whose path needs shell quoting.
        xz = subprocess.run(["xz", "-c"], input=module("uio"), capture_output=True, check=True).stdout
        write(modules / "kernel/drivers/uio/uio.ko", xz)
        write(modules / "kernel/drivers/uio/uio-pdrv-genirq.ko.xz", module("uio-pdrv-genirq"))
        write(modules / "kernel/odd/dep$(x)'q.ko", module("odd"))
        dep = dep.replace("kernel/drivers/uio/uio_pdrv_genirq.ko.xz: kernel/drivers/uio/uio.ko.xz",
                          "kernel/drivers/uio/uio-pdrv-genirq.ko.xz: kernel/drivers/uio/uio.ko kernel/odd/dep$(x)'q.ko")
        dep = dep.replace("kernel/drivers/uio/uio.ko.xz:", "kernel/drivers/uio/uio.ko:")
        (modules / "modules.dep").write_text(dep)
        entries = entries_of(env)
        init = entries["init"][5].decode()
        base = "/lib/modules/6.12-fixture/"
        assert f"insmod {base}kernel/drivers/uio/uio-pdrv-genirq.ko of_id=generic-uio ||" in init, init
        assert f"insmod {shlex.quote(base + "kernel/odd/dep$(x)'q.ko")} ||" in init, init
        subprocess.run(["sh", "-n"], input=init.encode(), check=True)
        assert entries["lib/modules/6.12-fixture/kernel/drivers/uio/uio.ko"][5] == module("uio")
        assert entries["lib/modules/6.12-fixture/kernel/drivers/uio/uio-pdrv-genirq.ko"][5] == module("uio-pdrv-genirq")
        # Non-canonical or escaping modules.dep paths are refused.
        for bad in ["../../../etc/evil.ko", "kernel//evil.ko", "/kernel/evil.ko", "kernel/./evil.ko"]:
            (modules / "modules.dep").write_text(dep + f"{bad}:\n")
            refused(env, "modules.dep entry is not a canonical relative path")
        # A module that is not ELF after decompression is refused.
        (modules / "modules.dep").write_text(dep)
        write(modules / "kernel/drivers/uio/uio.ko", b"not a module\n")
        refused(env, "is not an ELF file after decompression")


if __name__ == "__main__":
    sys.exit(main())
