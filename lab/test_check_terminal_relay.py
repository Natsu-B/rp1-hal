import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "relay", Path(__file__).with_name("check-terminal-relay.py")
)
relay = importlib.util.module_from_spec(spec)
spec.loader.exec_module(relay)

# The end of ping-baseline-irq's ISRAM service loop with the relay inlined: the epoch comparison,
# the wait, and the cold pulse and failure count behind their long-branch thunks.
HEAD = """\
10000b0a <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run>:
10000b0a:	ldrd	r2, r3, [sp, #544]
10000b0e:	eors	r1, r3
10000b10:	eors	r0, r2
10000b12:	orrs	r0, r1
10000b14:	bne.n	10000b4e <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x680>
10000b16:	ldr	r2, [r7, #8]
10000b18:	eor.w	r0, r5, #1
10000b1c:	tst.w	r0, sl
10000b20:	beq.n	10000b40 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x672>
10000b22:	ldr	r0, [r2, #0]
10000b24:	cbz	r0, 10000b3e <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x670>
10000b26:	movw	r1, #49192
10000b2a:	movt	r1, #16394
10000b2e:	ldr	r0, [r1, #0]
10000b30:	wfe
10000b32:	ldr	r1, [r1, #0]
10000b34:	subs	r0, r1, r0
10000b36:	ldr	r1, [r2, #28]
10000b38:	add	r0, r1
10000b3a:	str	r0, [r2, #28]
10000b3c:	b.n	10000b40 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x672>
10000b3e:	wfe
10000b40:	ldrb.w	r0, [sp, #296]
10000b44:	str	r2, [sp, #532]
10000b46:	cmp	r0, #0
10000b48:	beq.w	1000056c <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x9e>
10000b4c:	b.n	10000bc0 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x6f2>
10000b4e:	add	r0, sp, #520
10000b50:	bl	100013e2 <__Thumbv7ABSLongThunk__RNvMs2_NtCs20oTlBVFhtt_8rp1_link6notifyNtB5_11VectorOwner19pulse_new_terminals>
10000b54:	lsls	r0, r0, #31
10000b56:	ittt	ne
10000b58:	uxtbne	r1, r1
10000b5a:	addne.w	r0, sp, #520
10000b5e:	blne	100013ec <__Thumbv7ABSLongThunk__RINvMNtNtCs20oTlBVFhtt_8rp1_link6notify5relayNtB3_13TerminalRelay5countNCNvCs8Ry9sqhiEWE_17ping_baseline_irq3runs0_0EB1b_>
10000b62:	b.n	10000b16 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x648>

100013e2 <__Thumbv7ABSLongThunk__RNvMs2_NtCs20oTlBVFhtt_8rp1_link6notifyNtB5_11VectorOwner19pulse_new_terminals>:
100013e2:	movw	ip, #10305
100013ec <__Thumbv7ABSLongThunk__RINvMNtNtCs20oTlBVFhtt_8rp1_link6notify5relayNtB3_13TerminalRelay5countNCNvCs8Ry9sqhiEWE_17ping_baseline_irq3runs0_0EB1b_>:
100013ec:	movw	ip, #9183
"""

# The same loop at a9f48df: the whole relay is #[cold] and called through a thunk every iteration.
BASE = """\
10000a94 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run>:
10000a94:	adds	r1, r0, #1
10000a96:	bne.n	10000b1c <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x64e>
10000a98:	ldrb.w	r0, [sp, #568]
10000a9c:	eor.w	r5, r0, #1
10000aa0:	mov	r0, r9
10000aa2:	bl	10001364 <__Thumbv7ABSLongThunk__RNvMNtCsgRDBmaaEI5h_13ping_firmware8baselineNtB2_5Probe6report>
10000aa6:	add	r0, sp, #520
10000aa8:	bl	1000136e <__Thumbv7ABSLongThunk__RINvMNtNtCs20oTlBVFhtt_8rp1_link6notify5relayNtB3_13TerminalRelay5relayNCNvCs8Ry9sqhiEWE_17ping_baseline_irq3runs0_0EB1b_>
10000aac:	ldr	r2, [sp, #48]
10000aae:	cbnz	r6, 10000ad6 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x608>
10000ab0:	cbz	r5, 10000ad6 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x608>
10000ab2:	ldr.w	r0, [r9]
10000ab6:	cbz	r0, 10000ad4 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x606>
10000ab8:	movw	r1, #49192
10000abc:	movt	r1, #16394
10000ac0:	ldr	r0, [r1, #0]
10000ac2:	wfe
10000ac4:	ldr	r1, [r1, #0]
10000ac6:	subs	r0, r1, r0
10000ac8:	ldr.w	r1, [r9, #28]
10000acc:	add	r0, r1
10000ace:	str.w	r0, [r9, #28]
10000ad2:	b.n	10000ad6 <_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run+0x608>
10000ad4:	wfe

10001364 <__Thumbv7ABSLongThunk__RNvMNtCsgRDBmaaEI5h_13ping_firmware8baselineNtB2_5Probe6report>:
10001364:	movw	ip, #10289
1000136e <__Thumbv7ABSLongThunk__RINvMNtNtCs20oTlBVFhtt_8rp1_link6notify5relayNtB3_13TerminalRelay5relayNCNvCs8Ry9sqhiEWE_17ping_baseline_irq3runs0_0EB1b_>:
1000136e:	movw	ip, #9055
"""

THUNK = "__Thumbv7ABSLongThunk__RNvNtCscOkPX5vGxq1_6rp1_rt6status8terminal"
REPORT = "__Thumbv7ABSLongThunk__RNvMNtCsgRDBmaaEI5h_13ping_firmware8baselineNtB2_5Probe6report"


class CheckTerminalRelay(unittest.TestCase):
    def test_inlined_relay(self):
        self.assertEqual(relay.check(HEAD), ["_RNvCs8Ry9sqhiEWE_17ping_baseline_irq3run"])

    def test_rejects_the_cold_relay(self):
        with self.assertRaisesRegex(ValueError, "not in ISRAM"):
            relay.check(BASE)

    def test_rejects_mutated_loops(self):
        for before, after, error in [
            # The fast check removed: the pulse is called on every iteration.
            ("10000b14:\tbne.n", "10000b14:\tnop\n10000b15:\tb.n", "no epoch comparison"),
            # The equal edge calls code outside ISRAM before the wait.
            ("10000b16:\tldr\tr2, [r7, #8]",
             "10000b16:\tbl\t100013e2 <__Thumbv7ABSLongThunk_x>", "equal edge"),
            # The equal edge enters the failure count.
            ("10000b18:\teor.w\tr0, r5, #1",
             "10000b18:\tbl\t100013ec <__Thumbv7ABSLongThunk__RINvMNtNtCs20oTlBVFhtt_8rp1_link6notify5relay"
             "NtB3_13TerminalRelay5countNCNvCs8Ry9sqhiEWE_17ping_baseline_irq3runs0_0EB1b_>", "equal edge"),
            # The status reader left ISRAM.
            ("10000b0e:\teors\tr1, r3", f"10000b0e:\tbl\t10001500 <{THUNK}>", "hot code"),
            # The baseline probe's per-iteration check left ISRAM.
            ("10000b0e:\teors\tr1, r3", f"10000b0e:\tbl\t10001500 <{REPORT}>", "hot code"),
        ]:
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, error):
                self.assertIn(before, HEAD)
                relay.check(HEAD.replace(before, after, 1))


if __name__ == "__main__":
    unittest.main()
