#!/usr/bin/env python3
"""Program L on a cycle model of one PIO state machine (README "Program L").

The model executes the 23 instruction words that `verify.py` checks in the header, one per
cycle, for one SM at offset 0, with the entry's WAIT on the SM's gate flag, JMP PIN on the
synchronized input, PUSH BLOCK into an 8-word RX FIFO and a restart that keeps the FIFO. That
both SMs see one clear of their two flags in the same cycle is a hardware premise (README) and
is not modelled; the gate record (RWIN_END_CAPTURE gate) is its per-row evidence. It checks the ledger, the start record, heartbeats, edges, RX-full stalls
and the fill's sentinel spacing, and that `verify.decode` brackets every recorded change and
that the fixture encoder in `test_verify.py` produces the same words as the model."""
from pathlib import Path
import runpy
import unittest

HERE = Path(__file__).parent
V = runpy.run_path(str(HERE / "verify.py"))
PROGRAM, decode = V["PROGRAM"], V["decode"]
MASK = 0xFFFF_FFFF


class Machine:
    """One SM running `words` from address 0. `pin(t)` is the synchronized input at cycle t;
    `drain(t)` says whether the DMA pops one RX word at cycle t; `flag(t)` whether the SM's gate
    flag is set at cycle t."""

    def __init__(self, words, tx, pin, drain=lambda t: True, fifo=8, flag=lambda t: False):
        self.words, self.tx, self.pin, self.drain, self.depth = words, list(tx), pin, drain, fifo
        self.flag = flag
        self.pc, self.x, self.y, self.isr, self.osr = 0, 0, 0, 0, 0
        self.rx, self.out, self.stalled, self.samples, self.t = [], [], False, [], 0

    def step(self):
        t, w = self.t, self.words[self.pc]
        op, nxt = w >> 13, (self.pc + 1) % 32
        if op == 0:  # JMP
            cond, addr = (w >> 5) & 7, w & 0x1F
            if cond == 0:
                take = True
            elif cond == 2:  # X--
                take = self.x != 0
                self.x = (self.x - 1) & MASK
            elif cond == 6:  # PIN
                take = bool(self.pin(t))
                self.samples.append(t)
            else:
                raise AssertionError(f"condition {cond} not modelled")
            nxt = addr if take else nxt
        elif op == 1:  # WAIT 0 IRQ 4 REL: stall while the flag is set
            assert w == 0x2054, "only the gate's WAIT"
            if self.flag(t):
                nxt = self.pc
        elif op == 2:  # IN src, 32
            assert w & 0x1F == 0 and (w >> 5) & 7 == 1, "only IN X, 32"
            self.isr = self.x
        elif op == 4:
            if w & 0x80:  # PULL BLOCK
                if not self.tx:
                    nxt = self.pc
                else:
                    self.osr = self.tx.pop(0)
            else:  # PUSH BLOCK
                if len(self.rx) >= self.depth:
                    self.stalled, nxt = True, self.pc
                else:
                    self.rx.append(self.isr)
                    self.isr = 0
        elif op == 5:  # MOV dest, op src
            dest, inv, src = (w >> 5) & 7, (w >> 3) & 3, w & 7
            value = {1: self.x, 2: self.y, 3: 0, 7: self.osr}[src]
            value = (~value & MASK) if inv == 1 else value
            if dest == 1:
                self.x = value
            elif dest == 2:
                self.y = value
            elif dest == 6:
                self.isr = value
            else:
                raise AssertionError("destination not modelled")
        else:
            raise AssertionError(f"opcode {op} not modelled")
        if self.rx and self.drain(t):
            self.out.append((t, self.rx.pop(0)))
        self.pc, self.t = nxt, t + 1

    def run(self, until):
        while self.t < until:
            self.step()
        return self

    def restart(self, tx):
        """HAL restart: X = Y = 0, PC = entry; the RX FIFO is kept."""
        self.pc, self.x, self.y, self.isr = 0, 0, 0, 0
        self.tx = list(tx)


def level(changes):
    def pin(t):
        v = 0
        for at, val in changes:
            if at <= t:
                v = val
        return v
    return pin


T_ENC = runpy.run_path(str(HERE / "test_verify.py"), run_name="fixture")["encode"]


class Ledger(unittest.TestCase):
    N0 = 5

    def machine(self, changes, until, **kw):
        return Machine(PROGRAM, [self.N0], level(changes), **kw).run(until)

    def test_start_record_and_heartbeats(self):
        m = self.machine([], 200)
        words = [w for _, w in m.out]
        self.assertEqual(words[0], ~self.N0 & MASK)
        self.assertTrue(all(w == ~self.N0 & MASK for w in words))
        # Samples at T0+3, T0+4 (FIRST_SAMPLE), then a heartbeat every 2*N0 + 6 cycles.
        self.assertEqual(m.samples[:2], [3, V["FIRST_SAMPLE"]])
        beats = [t for t in m.samples if t >= 10]
        self.assertEqual(beats[0], 10)
        hb = [s for s in m.samples]
        gaps = sorted(set(b - a for a, b in zip(hb, hb[1:])))
        self.assertEqual(gaps, [1, 2, 6])

    def test_ledger_per_path(self):
        m = self.machine([(40, 1), (60, 0)], 200)
        gaps = set(b - a for a, b in zip(m.samples, m.samples[1:]))
        self.assertLessEqual(gaps, {1, 2, 4, 5, 6})
        self.assertIn(4, gaps)
        self.assertIn(5, gaps)

    def test_decode_brackets_every_change(self):
        for rise in range(10, 40):
            for width in (7, 8, 13, 30):
                changes = [(rise, 1), (rise + width, 0)]
                m = self.machine(changes, 300)
                edges, *_ = decode([w for _, w in m.out], n0=self.N0)
                self.assertEqual([k for k, *_ in edges], ["rise", "fall"], (rise, width))
                for (kind, lo, hi), (at, _) in zip(edges, changes):
                    self.assertTrue(lo < at <= hi, (rise, width, kind, lo, at, hi))
                    self.assertLessEqual(hi - lo, 6)

    def test_short_pulse_can_vanish_and_long_one_cannot(self):
        lost = [r for r in range(10, 60)
                if not decode([w for _, w in self.machine([(r, 1), (r + 1, 0)], 200).out],
                              n0=self.N0)[0]]
        self.assertTrue(lost)
        for r in range(10, 60):
            edges, *_ = decode([w for _, w in self.machine([(r, 1), (r + 7, 0)], 200).out],
                              n0=self.N0)
            self.assertEqual(len(edges), 2, r)

    def test_identical_first_zero_from_opposite_levels(self):
        rise = self.machine([(4, 1)], 40)
        fall = Machine(PROGRAM, [self.N0], level([(0, 1), (4, 0)])).run(40)
        self.assertEqual(rise.out[0][1], 0)
        self.assertEqual(fall.out[0][1], 0)
        for m in (rise, fall):
            with self.assertRaises(V["Invalid"]):
                decode([w for _, w in m.out], n0=self.N0)

    def test_gate_moves_the_origin_to_its_clear(self):
        # Held at the entry until the flag clears at cycle g: every sample moves by g, and the
        # words decode against an origin at g. Two SMs with different inputs share the origin.
        changes = [(30, 1), (44, 0)]
        for g in (1, 5, 17, 300):
            held = Machine(PROGRAM, [self.N0], level([(at + g, v) for at, v in changes]),
                           flag=lambda t, g=g: t < g).run(g + 200)
            free = self.machine(changes, 200)
            self.assertEqual(held.samples, [t + g for t in free.samples], g)
            self.assertEqual([w for _, w in held.out], [w for _, w in free.out], g)
            other = Machine(PROGRAM, [self.N0], level([]), flag=lambda t, g=g: t < g).run(g + 200)
            self.assertEqual(other.samples[0], held.samples[0])
            self.assertEqual(held.samples[1], g + V["FIRST_SAMPLE"])
            edges, *_ = decode([w for _, w in held.out], n0=self.N0)
            for (kind, lo, hi), (at, _) in zip(edges, changes):
                self.assertTrue(lo < at <= hi, (g, kind, lo, at, hi))

    def test_fill_passes_a_clear_gate(self):
        m = Machine(PROGRAM, [self.N0], level([]), flag=lambda t: t < 50).run(120)
        m.restart([1])
        start = m.t
        m.run(start + 20)
        # The restart cleared nothing the fill needs: the entry's WAIT passes at once.
        self.assertEqual([t for t in m.samples if t >= start][:2], [start + 3, start + 4])

    def test_back_to_back_edges(self):
        changes = [(20, 1), (26, 0), (32, 1), (38, 0)]
        edges, *_ = decode([w for _, w in self.machine(changes, 300).out], n0=self.N0)
        self.assertEqual(len(edges), 4)

    def test_rx_full_stalls_and_sets_the_flag(self):
        m = self.machine([], 400, drain=lambda t: False)
        self.assertTrue(m.stalled)
        self.assertEqual(len(m.rx), 8)

    def test_fill_sentinel(self):
        m = self.machine([], 50)
        m.restart([1])
        start = m.t
        m.run(start + 60)
        fill = [(t, w) for t, w in m.out if t >= start and w == 0xFFFF_FFFE]
        self.assertEqual(fill[0][0], start + 7)  # sample at start + 4, push 3 cycles later
        self.assertTrue(fill)
        times = [t for t, _ in fill]
        self.assertTrue(all(b - a == 8 for a, b in zip(times, times[1:])), times)

    def test_stop_pc_tells_a_half_assembled_record(self):
        changes = [(30, 1), (44, 0)]
        record_pcs = V["RECORD_PCS"]
        for stop in range(20, 140):
            m = self.machine(changes, stop)
            pushed = [w for _, w in m.out] + m.rx
            last = max(t for t in m.samples if t < stop)
            want = T_ENC(changes, last, n0=self.N0)
            # PC 5 or 18 is the counter decision after a sample: a heartbeat may be pending.
            if m.pc in record_pcs | {5, 18}:
                self.assertIn(len(pushed), (len(want) - 1, len(want)), stop)
            else:
                self.assertEqual(pushed, want, (stop, m.pc))

    def test_fill_orders_the_rx_tail_before_the_sentinel(self):
        # The DMA stops draining: words stay in the RX FIFO when the SM is stopped.
        m = self.machine([(20, 1), (30, 0), (40, 1), (50, 0)], 120, drain=lambda t: t < 25)
        tail = list(m.rx)
        self.assertTrue(tail)
        m.drain = lambda t: True
        m.restart([1])
        start = m.t
        m.run(start + 40)
        words = [w for _, w in m.out]
        rows, sentinel = V["split_stream"](words)
        self.assertTrue(sentinel)
        self.assertEqual(rows[-len(tail):], tail)

    def test_rx_stall_is_sticky(self):
        m = self.machine([], 300, drain=lambda t: False)
        self.assertTrue(m.stalled)
        m.drain = lambda t: True
        m.run(400)
        self.assertTrue(m.stalled)  # FDEBUG RXSTALL stays set until cleared

    def test_encoder_matches_model(self):
        T = runpy.run_path(str(HERE / "test_verify.py"), run_name="fixture")
        for changes in ([], [(20, 1), (45, 0)], [(4, 1), (10, 0)], [(11, 1), (12, 0), (50, 1)],
                        [(30, 1), (36, 0), (42, 1), (48, 0), (130, 1)]):
            m = self.machine(changes, 400)
            model = [w for _, w in m.out]
            enc = T["encode"](changes, m.samples[-1] - 1, n0=self.N0)
            self.assertEqual(enc, model[:len(enc)], changes)
            self.assertGreaterEqual(len(enc), len(model) - 1)


if __name__ == "__main__":
    unittest.main()
