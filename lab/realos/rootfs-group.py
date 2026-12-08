#!/usr/bin/env python3
"""Add a system group (and optionally a member) to an offline root's etc/group and etc/gshadow.

usage: rootfs-group.py <root> <group> [<user>]

Edits the files in place of a package tool, without chroot: each changed file is replaced by
a new file with the same mode, owner and extended attributes. A group that exists is kept with
its ID. A user that is not in the root's etc/passwd is not created; the command to run on the
target is printed instead. prepare-rootfs.sh saves both files before calling this, so
`prepare-rootfs.sh --restore` removes the group again.
"""
import os
from pathlib import Path
import re
import sys
import tempfile

NAME = re.compile(r"[a-z_][a-z0-9_-]*\$?")


def read_lines(path):
    text = path.read_text()
    return text.splitlines(), text


def login_defs(root, key, default):
    # The root's own range for system groups, as groupadd -r reads it.
    try:
        lines = (root / "etc/login.defs").read_text().splitlines()
    except FileNotFoundError:
        return default
    for line in lines:
        fields = line.split()
        if len(fields) >= 2 and fields[0] == key and fields[1].isdigit():
            return int(fields[1])
    return default


def system_gid(root, lines):
    # groupadd -r takes the highest free ID of the system range.
    used = {int(f[2]) for f in (line.split(":") for line in lines) if len(f) >= 3 and f[2].isdigit()}
    low = login_defs(root, "SYS_GID_MIN", 100)
    high = login_defs(root, "SYS_GID_MAX", 999)
    for gid in range(high, low - 1, -1):
        if gid not in used:
            return gid
    raise ValueError(f"no free system group ID in {low}..{high}")


def replace(path, lines):
    # Keep the mode, owner and extended attributes of the file being replaced.
    st = path.stat()
    fd, name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    tmp = Path(name)
    try:
        with os.fdopen(fd, "w") as f:
            f.write("".join(line + "\n" for line in lines))
        os.chown(tmp, st.st_uid, st.st_gid)
        os.chmod(tmp, st.st_mode & 0o7777)
        for attr in os.listxattr(path):
            os.setxattr(tmp, attr, os.getxattr(path, attr))
        tmp.replace(path)
    finally:
        if tmp.exists():
            tmp.unlink()


def with_member(fields, index, user):
    members = [m for m in fields[index].split(",") if m]
    if user in members:
        return None
    fields[index] = ",".join(members + [user])
    return ":".join(fields)


def edit(path, group, entry, member_index, user):
    """Ensure `group` is in the file at `path`; return True if the file changed."""
    lines, _ = read_lines(path)
    rows = [line.split(":") for line in lines]
    index = next((i for i, f in enumerate(rows) if f[0] == group), None)
    if index is None:
        lines.append(entry)
        index = len(lines) - 1
        rows.append(entry.split(":"))
    elif user is None:
        return False
    if user is not None:
        fields = rows[index]
        if len(fields) <= member_index:
            raise ValueError(f"malformed {group} entry in {path.name}")
        changed = with_member(fields, member_index, user)
        if changed is not None:
            lines[index] = changed
    if lines == read_lines(path)[0]:
        return False
    replace(path, lines)
    return True


def main(root, group, user=None):
    root = Path(root)
    for name in [group] + ([user] if user else []):
        if not NAME.fullmatch(name):
            raise ValueError(f"invalid group or user name: {name}")
    group_file = root / "etc/group"
    if not group_file.is_file() or group_file.is_symlink():
        raise ValueError("etc/group must be a regular file in ROOTFS")
    lines, _ = read_lines(group_file)
    existing = next((f for f in (line.split(":") for line in lines) if f[0] == group), None)
    if user is not None:
        passwd = root / "etc/passwd"
        users = {line.split(":")[0] for line in read_lines(passwd)[0]} if passwd.is_file() else set()
        if user not in users:
            print(f"user {user} is not in etc/passwd of ROOTFS; on the target, as root: usermod -aG {group} {user}")
            user = None
    if existing is not None:
        gid = existing[2]
        print(f"group {group} exists in etc/group (gid {gid})")
    else:
        gid = system_gid(root, lines)
    if edit(group_file, group, f"{group}:x:{gid}:", 3, user):
        print(f"wrote etc/group ({group} gid {gid}{', member ' + user if user else ''})")
    gshadow = root / "etc/gshadow"
    if gshadow.is_file() and not gshadow.is_symlink():
        if edit(gshadow, group, f"{group}:!::", 3, user):
            print("wrote etc/gshadow")


if __name__ == "__main__":
    try:
        if len(sys.argv) not in (3, 4):
            raise ValueError(__doc__.strip().splitlines()[2])
        main(*sys.argv[1:])
    except (OSError, ValueError) as error:
        sys.exit(str(error))
