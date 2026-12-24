#!/usr/bin/env python3
"""Capture-helper substitutes used only on the dry run's temporary bench."""

import hashlib
import json
import os
from pathlib import Path
import re
import sys

sys.dont_write_bytecode = True
root = Path(os.environ["PM_DRY_ROOT"])
src = Path(os.environ["PM_SRC"])
sys.path.insert(0, str(src.parent))
from test_pm_instrument import rtt_lines, shell, uart_lines


def launch(phase):
    restore = phase.name == "restore-realos"
    if restore:
        identity, note = "9db702c598ec0518", 2
    else:
        package = next((root / "task").glob("packages-*"))
        identity = (package / "BUNDLE-ID").read_text().strip()
        note = 772
    manifest = (Path(os.environ["TFTP_DIR"]) / "manifest.txt").read_text().splitlines()
    assert manifest[0].split()[1].startswith(identity)
    (phase / "identity").write_text(identity)
    (phase / "continuous/uart10.raw").write_bytes(
        f"power-on-reset 1\r\nbundle ok: rp1.bundle={identity} size=1\r\nnote v{note} ok\r\n"
        "final-DTB checks passed\r\nkernel sha256 8d9872ada92cae23 jumping to Linux at EL2\r\n"
        "\x1b[?2004hroot@cm5:~# ".encode()
    )
    if not restore:
        (phase / "continuous/uart0.raw").write_bytes("\r\n".join(uart_lines()).encode() + b"\r\n")
    with (root / "boots").open("a") as output:
        print(phase.name, file=output)
    print(json.dumps({"rc": 0, "output": "OK\n"}))


def console(phase, command):
    restore = phase.name == "restore-realos"
    if command.startswith("cat /proc/cmdline"):
        bundle = (phase / "identity").read_text()
        boot_id = "2" if restore else "1"
        data = (f"rp1.bundle={bundle} rw\nBOOT_ID={boot_id * 8}-0000-0000-0000-000000000000\n"
                f"host:root nfs\n{os.environ['KERNEL_RELEASE']}")
    elif command.startswith("sha256sum "):
        path, = re.findall(r"'(/[^']+)'", command)
        digest = hashlib.sha256((root / "rootfs" / path.lstrip("/")).read_bytes()).hexdigest()
        data = f"{digest}  {path}"
    elif command.endswith(" start"):
        data = "PM_START generation=14"
    elif " measure " in command:
        _, path = re.findall(r"'(/[^']+)'", command)
        rtt = "\n".join(rtt_lines()) + "\n"
        if os.environ["PM_DRY_OUTCOME"] == "bad-wake":
            rtt = rtt.replace("woken=1", "woken=0", 1)
        (root / "rootfs" / path.lstrip("/")).write_text(rtt)
        data = ("PM_RTT_CONSOLE row=idle exact_wakes=1\n"
                "PM_RTT_CONSOLE row=loaded exact_wakes=1\nPM_RTT_END generation=14")
    elif "rp1-realos-check" in command:
        assert restore
        data = "DOORBELL_MODE=polling DOORBELL_RC=0\nREALOS_CHECK_END\nREALOS_CHECK_RESULT=PASS"
    elif command == "dmesg" or "systemctl is-system-running" in command or "/run)" in command:
        data = "ok"
    else:
        raise ValueError(command)
    sys.stdout.buffer.write(shell(command, data))


def main():
    phase = Path(sys.argv[1])
    assert phase.is_relative_to(root / "logs")
    op = sys.argv[2]
    if op == "phase-start":
        (phase / "continuous").mkdir()
        (phase / "continuous/uart0.raw").touch()
        (phase / "continuous/uart10.raw").touch()
    elif op == "phase-stop":
        (phase / "continuous/events.jsonl").write_text('{"kind":"capture_stop","errors":[]}\n')
    elif op == "cm5" and sys.argv[3:] == ["force-boot"]:
        launch(phase)
    else:
        assert int(op) > 0
        console(phase, sys.argv[3])


if __name__ == "__main__":
    main()
