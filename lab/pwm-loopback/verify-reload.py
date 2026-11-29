#!/usr/bin/env python3
"""Score one boot of the PWM reload fixture."""

import re
import sys
from pathlib import Path


def verify(data, pwm0_core):
    rows = {}
    for kind, body in re.findall(r"^PWM_RELOAD_(PERIOD|TIMEOUT) (.*)$", data, re.M):
        row = {key: int(value) for key, value in re.findall(r"(\w+)=(\d+)", body)}
        key = (kind, row["phase"], row["block"], row["channel"])
        assert key not in rows, key
        rows[key] = row
    assert re.findall(r"^PWM_RELOAD_READY phase=(\d)$", data, re.M) == ["1", "2"]
    assert re.findall(r"^PWM_RELOAD_END phase=(\d)$", data, re.M) == ["1", "2"]
    for phase in (1, 2):
        for block in range(2):
            for channel in range(4):
                for kind, count in (("PERIOD", 1_000), ("TIMEOUT", 100)):
                    row = rows.pop((kind, phase, block, channel))
                    assert row["core"] == pwm0_core ^ block, row
                    assert row["n"] == row["entries"] == count, row
                    assert row["strays"] == row["mask"] == 0, row
                    if kind == "PERIOD":
                        assert 950 <= row["min"] <= row["max"] <= 1_050, row
                        assert 990_000 <= row["total"] <= 1_010_000, row
                    else:
                        assert 500 <= row["min"] <= row["max"] <= 600, row
    assert not rows, rows
    print(f"PWM_RELOAD_VERIFY pwm0_core={pwm0_core} reloads=16000 timeouts=1600")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).read_text(errors="replace"), int(sys.argv[2]))
