#!/usr/bin/env python3
"""Plan or apply a system group (and optionally a member) in an offline root's account files.

usage: rootfs-group.py check|apply <root> <group> [<user>]

`check` validates everything and prints the plan without writing. `apply` makes the same plan,
stages the new etc/group and etc/gshadow as etc/.group.rp1-new and etc/.gshadow.rp1-new (same
mode, owner and extended attributes), then renames them into place. prepare-rootfs.sh saves
etc/group, etc/gshadow (present or absent) and both staging names before calling `apply`, so
`prepare-rootfs.sh --restore` also recovers a run stopped between the two renames.

The account files are read inside the root only: etc and each file must be a real directory
or regular file, never a symbolic link. A missing etc/gshadow stays missing. A group that
exists keeps its ID; a missing etc/gshadow row of an existing group is created from the
group's final member list. A user that is not in the root's etc/passwd is not created; the
command to run on the target is printed instead.
"""
import os
from pathlib import Path
import re
import stat
import sys

# The group name rule of rp1-build (metadata::valid_uio_group), which writes GROUP="<name>".
GROUP = re.compile(r"[a-z0-9_]+")
USER = re.compile(r"[a-z_][a-z0-9_-]*\$?")
STAGE = {"group": ".group.rp1-new", "gshadow": ".gshadow.rp1-new"}


def regular(path, required):
    """The lines of a regular, non-link account file; None if absent and not required."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        if required:
            raise ValueError(f"etc/{path.name} is missing in ROOTFS")
        return None
    if not stat.S_ISREG(st.st_mode):
        raise ValueError(f"etc/{path.name} must be a regular file in ROOTFS, not a link or other type")
    return path.read_text().splitlines()


def login_defs(lines):
    values = {}
    for line in lines or []:
        fields = line.split()
        if len(fields) >= 2 and not fields[0].startswith("#"):
            values[fields[0]] = fields[1]

    def number(key, default):
        value = values.get(key)
        if value is None:
            return default
        if not value.isdigit():
            raise ValueError(f"etc/login.defs: {key} is not a number: {value}")
        return int(value)

    # shadow's documented defaults (login.defs(5)): GID_MIN 1000, SYS_GID_MIN 101,
    # SYS_GID_MAX GID_MIN - 1.
    gid_min = number("GID_MIN", 1000)
    return number("SYS_GID_MIN", 101), number("SYS_GID_MAX", gid_min - 1)


def row(lines, name, file):
    """Index of the only row of `name` (None if absent); the row must have four fields."""
    found = [i for i, line in enumerate(lines) if line.split(":", 1)[0] == name]
    if len(found) > 1:
        raise ValueError(f"etc/{file} has {len(found)} rows for {name}")
    if found and len(lines[found[0]].split(":")) != 4:
        raise ValueError(f"etc/{file}: malformed row for {name}")
    return found[0] if found else None


def members(line):
    return [m for m in line.split(":")[3].split(",") if m]


def plan(root, group, user):
    """New content of etc/group and etc/gshadow (None: unchanged or absent) and messages."""
    if not GROUP.fullmatch(group):
        raise ValueError(f"invalid group name {group!r} (rp1-build allows [a-z0-9_]+)")
    if user is not None and not USER.fullmatch(user):
        raise ValueError(f"invalid user name {user!r}")
    etc = root / "etc"
    if etc.is_symlink() or not etc.is_dir():
        raise ValueError("etc must be a directory in ROOTFS, not a link")
    group_lines = regular(etc / "group", True)
    shadow_lines = regular(etc / "gshadow", False)
    passwd = regular(etc / "passwd", False)
    defs = regular(etc / "login.defs", False)
    notes = []
    if user is not None and user not in {line.split(":", 1)[0] for line in passwd or []}:
        notes.append(f"user {user} is not in etc/passwd of ROOTFS; on the target, as root: usermod -aG {group} {user}")
        user = None

    new_group = list(group_lines)
    index = row(new_group, group, "group")
    if index is None:
        low, high = login_defs(defs)
        if low > high:
            raise ValueError(f"empty system group ID range {low}..{high} in etc/login.defs")
        used = set()
        for line in group_lines:
            fields = line.split(":")
            if len(fields) >= 3 and fields[2].isdigit():
                used.add(int(fields[2]))
        # groupadd -r: the highest free ID of the system range.
        gid = next((g for g in range(high, low - 1, -1) if g not in used), None)
        if gid is None:
            raise ValueError(f"no free system group ID in {low}..{high}")
        new_group.append(f"{group}:x:{gid}:")
        index = len(new_group) - 1
        notes.append(f"group {group}: add with gid {gid}")
    else:
        gid = new_group[index].split(":")[2]
        notes.append(f"group {group} exists in etc/group (gid {gid})")
    final = members(new_group[index])
    if user is not None:
        if user in final:
            notes.append(f"user {user} is already in group {group}")
        else:
            final.append(user)
            fields = new_group[index].split(":")
            fields[3] = ",".join(final)
            new_group[index] = ":".join(fields)
            notes.append(f"user {user}: add to group {group}")

    new_shadow = None
    if shadow_lines is not None:
        new_shadow = list(shadow_lines)
        s = row(new_shadow, group, "gshadow")
        if s is None:
            new_shadow.append(f"{group}:!::{','.join(final)}")
        elif user is not None and user not in members(new_shadow[s]):
            fields = new_shadow[s].split(":")
            fields[3] = ",".join(members(new_shadow[s]) + [user])
            new_shadow[s] = ":".join(fields)
        if new_shadow == shadow_lines:
            new_shadow = None
    if new_group == group_lines:
        new_group = None
    return {"group": new_group, "gshadow": new_shadow}, notes


def stage(etc, name, lines):
    # Keep the mode, owner and extended attributes of the file being replaced.
    path, tmp = etc / name, etc / STAGE[name]
    st = os.lstat(path)
    tmp.unlink(missing_ok=True)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write("".join(line + "\n" for line in lines))
    os.chown(tmp, st.st_uid, st.st_gid)
    os.chmod(tmp, st.st_mode & 0o7777)
    for attr in os.listxattr(path, follow_symlinks=False):
        os.setxattr(tmp, attr, os.getxattr(path, attr, follow_symlinks=False), follow_symlinks=False)
    return tmp, path


def main(action, root, group, user=None):
    if action not in ("check", "apply"):
        raise ValueError(__doc__.strip().splitlines()[2])
    # The same guard as prepare-rootfs.sh: an offline root file system, never the running one.
    if not root:
        raise ValueError("the root argument is empty")
    root = Path(root).resolve(strict=True)
    if os.path.samefile(root, "/") or not os.path.lexists(root / "etc/os-release"):
        raise ValueError(f"{root} is not an offline root file system (the running /, or no etc/os-release)")
    changes, notes = plan(root, group, user)
    for note in notes:
        print(note)
    if action == "check":
        return
    etc = root / "etc"
    # Stage both files before publishing either.
    staged = [stage(etc, name, lines) for name, lines in changes.items() if lines is not None]
    for tmp, path in staged:
        tmp.replace(path)
        print(f"wrote etc/{path.name}")


if __name__ == "__main__":
    try:
        if len(sys.argv) not in (4, 5):
            raise ValueError(__doc__.strip().splitlines()[2])
        main(*sys.argv[1:])
    except (OSError, ValueError) as error:
        sys.exit(str(error))
