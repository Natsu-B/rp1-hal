import unittest

from verify_edges import A, Missing, PINS, verify


def fixture():
    rows = ["GE 42 BEGIN 12595200 0"]

    def add(kind, i, fields, event=(0, 0, 0, 0)):
        rows.append(" ".join(map(str, ["GE", 42, kind, i, *fields, *event])))

    def event(t, high, lost=0):
        return t, int(high), 1 if high else 2, lost

    t = 2**32 - 1500
    for kind in ("RAW", "RISE"):
        for i in range(10):
            t += 100
            add(kind, i, [t, t+10, t+12, t+20, 201+i, 1, 7, 0],
                event(t+10, True) if kind == "RISE" else (0,)*4)
    times = []
    for i in range(16):
        t += 1137 + 217 * (i % 8) + (2000000 if i == 8 else 0)
        times.append(t)
        add("PAIR", i, [t, t+5, 0 if i % 2 else PINS, i+1, i+1, 1, 0, 0],
            event(t+3, i % 2 == 0))
    for i in range(8):
        add("DRAIN", i, [0]*8, event(times[8+i]+5, i % 2 == 0, 8 if i == 0 else 0))
    t += 100
    for i in range(2):
        add("FRESH", i, [t, t+5, PINS, 17, 17, 1, 1, 0], event(t+3, True))
    for i in range(2):
        t += 1100
        add("QUIET", i, [t, t+1000, t+1001, 1, 1, i, 1, 0])
    for i in range(2):
        t += 1100
        add("WAKE", i, [t, t+990, t+991, t+999, i, 1, PINS if i else A, 18+i],
            event(t+993, i))
    return rows + ["GE 42 END PASS"]


class Check(unittest.TestCase):
    def test_boundary_and_full_clock(self):
        result = verify("\n".join(fixture()), 42)
        self.assertIn("hook_us=10/10/10", result)
        self.assertIn("wake_us=6/6/6", result)

    def test_reject(self):
        for kind, i, col, value in [
            ("RAW", 1, 2, 0), ("RAW", 2, 4, 2**24), ("RAW", 1, 8, 1),
            ("RISE", 1, 0, 0), ("RISE", 2, 1, "+1"), ("RISE", 1, 3, 1),
            ("RISE", 3, 4, -1), ("RISE", 3, 4, "bad"), ("RISE", 4, 5, 2),
            *(("RISE", 4, 6, flags) for flags in (3, 5, 6)),
            ("RISE", 4, 8, "-1"), ("RISE", 4, 8, "+3"), ("RISE", 4, 9, 0),
            ("RISE", 4, 10, 3), ("RISE", 4, 11, 1), ("RISE", 4, 8, 2**64),
            ("PAIR", 1, 0, 0), ("PAIR", 0, 2, A), ("PAIR", 2, 3, 2),
            ("PAIR", 3, 4, 3), ("PAIR", 4, 5, 0), ("PAIR", 1, 11, 1),
            ("PAIR", 2, 8, "+3"), ("PAIR", 3, 9, 1), ("DRAIN", 1, 0, 1),
            ("DRAIN", 0, 11, 7), ("DRAIN", 1, 11, 8), ("DRAIN", 7, 8, "+1"),
            ("DRAIN", 1, 10, 1), ("DRAIN", 0, 8, "+1349"), ("DRAIN", 0, 8, 1),
            ("FRESH", 0, 5, 0), ("FRESH", 1, 1, "+1"), ("FRESH", 1, 11, 1),
            ("QUIET", 0, 2, "-2"), ("QUIET", 1, 3, 0), ("QUIET", 0, 4, 0),
            ("QUIET", 1, 5, 0), ("QUIET", 0, 5, 1), ("QUIET", 0, 6, 0),
            ("WAKE", 0, 0, "+990"), ("WAKE", 1, 2, "-2"), ("WAKE", 1, 4, 0),
            ("WAKE", 0, 4, 2), ("WAKE", 1, 5, 0), ("WAKE", 0, 6, 0),
            ("WAKE", 1, 7, 20), ("WAKE", 0, 8, "+7"), ("WAKE", 1, 10, 2),
        ]:
            with self.subTest(kind=kind, i=i, col=col, value=value):
                rows = fixture()
                idx = next(j for j, line in enumerate(rows) if line.startswith(f"GE 42 {kind} {i} "))
                fields = rows[idx].split()
                if isinstance(value, str) and value.startswith(("+", "-")):
                    value = int(fields[4+col]) + int(value)
                fields[4+col] = str(value)
                rows[idx] = " ".join(fields)
                with self.assertRaises(ValueError):
                    verify("\n".join(rows), 42)

    def test_wake_at_deadline(self):
        for mode in range(2):
            with self.subTest(mode=mode):
                rows = fixture()
                idx = next(j for j, line in enumerate(rows) if line.startswith(f"GE 42 WAKE {mode} "))
                fields = rows[idx].split()
                fields[7] = str(int(fields[5]) + 1000)
                rows[idx] = " ".join(fields)
                with self.assertRaisesRegex(ValueError, "deadline"):
                    verify("\n".join(rows), 42)

    def test_structure(self):
        rows = fixture()
        for bad in [rows[:3]+rows[4:], rows[:4]+rows[3:], rows[:-1]+[rows[1], rows[-1]],
                    ["GE 42 BEGIN 0 0"]+rows[1:], [rows[0][:-1]+"1"]+rows[1:],
                    rows[:-1]+["GE 42 END FAIL"], [rows[0], rows[1]+" 0"]+rows[2:],
                    [rows[0], rows[1].replace("42 ", "43 ")]+rows[2:]]:
            with self.assertRaises(ValueError):
                verify("\n".join(bad), 42)
        with self.assertRaises(ValueError):
            verify("\n".join(rows), 0)
        for bad in [[], rows[:-1], [rows[0], rows[1][:-2]]+rows[2:],
                    [rows[0], rows[1].replace(" 201 ", " 0 ")]+rows[2:]]:
            with self.assertRaises(Missing):
                verify("\n".join(bad), 42)


if __name__ == "__main__":
    unittest.main()
