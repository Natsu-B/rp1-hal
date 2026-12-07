#!/usr/bin/env python3
"""Score one boot of the PWM reload fixture."""

import re
import sys
from pathlib import Path

# Hardware procedures copy this file on its own, so it does not import lab/labverify
# (lab/test_copied_verifiers.py).
PHASES = (1, 2)
BLOCKS = 2
CHANNELS = 4
# Rows per (phase, block, channel): wrap-interrupt periods and timeout waits.
COUNTS = (("PERIOD", 1_000), ("TIMEOUT", 100))


def verify(data, pwm0_core):
    rows = {}
    for kind, body in re.findall(r"^PWM_RELOAD_(PERIOD|TIMEOUT) (.*)$", data, re.M):
        row = {key: int(value) for key, value in re.findall(r"(\w+)=(\d+)", body)}
        key = (kind, row["phase"], row["block"], row["channel"])
        assert key not in rows, f"duplicate row {key}"
        rows[key] = row
    for marker in ("READY", "END"):
        found = re.findall(rf"^PWM_RELOAD_{marker} phase=(\d)$", data, re.M)
        assert found == [str(phase) for phase in PHASES], f"PWM_RELOAD_{marker} phases {found}"
    for phase in PHASES:
        for block in range(BLOCKS):
            for channel in range(CHANNELS):
                for kind, count in COUNTS:
                    row = rows.pop((kind, phase, block, channel))
                    assert row["core"] == pwm0_core ^ block, f"handler core: {row}"
                    assert row["n"] == row["entries"] == count, f"{kind} count: {row}"
                    assert row["strays"] == row["mask"] == 0, f"stray interrupts or mask left set: {row}"
                    if kind == "PERIOD":
                        assert 950 <= row["min"] <= row["max"] <= 1_050, f"period: {row}"
                        assert 990_000 <= row["total"] <= 1_010_000, f"total of 1,000 periods: {row}"
                    else:
                        assert 500 <= row["min"] <= row["max"] <= 600, f"timeout: {row}"
    assert not rows, f"unexpected rows {rows}"
    slots = len(PHASES) * BLOCKS * CHANNELS
    (_, periods), (_, timeouts) = COUNTS
    print(f"PWM_RELOAD_VERIFY pwm0_core={pwm0_core} reloads={slots * periods} timeouts={slots * timeouts}")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).read_text(errors="replace"), int(sys.argv[2]))
