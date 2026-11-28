#!/usr/bin/env python3
"""Validate and decode the byte-exact firmware log from a normalized UART capture."""
import base64
import hashlib
import re
import sys
from pathlib import Path


def decode(text, terminal):
    captures = re.findall(
        r"^SPI25_WIRE_BEGIN size=(\d+) lost=(\d+) sha256=([a-f0-9]{64})\n"
        r"([A-Za-z0-9+/=\n]+)^SPI25_WIRE_END$",
        text, re.M,
    )
    assert len(captures) == 1, len(captures)
    size, lost, digest, wire = captures[0]
    payload = base64.b64decode(wire.replace("\n", ""), validate=True)
    assert len(payload) == int(size) and int(lost) == 0, (size, lost, len(payload))
    assert hashlib.sha256(payload).hexdigest() == digest, "UART payload digest"
    lines = payload.decode("ascii").splitlines()
    assert lines.count(terminal) == 1 and lines[-1] == terminal, terminal
    return payload


if __name__ == "__main__":
    path, terminal = sys.argv[1:]
    sys.stdout.buffer.write(decode(Path(path).read_text(), terminal))
