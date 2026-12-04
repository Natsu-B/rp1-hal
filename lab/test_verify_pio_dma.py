import contextlib
import importlib.util
import io
from pathlib import Path
import sys
import unittest


spec = importlib.util.spec_from_file_location(
    "verify_pio_dma", Path(__file__).parent / "pio-dma-parity" / "verify.py"
)
verifier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verifier)

sys.path.insert(0, str(Path(__file__).parent / "pio-dma-parity"))
spec = importlib.util.spec_from_file_location("verify_tx", Path(sys.path[0]) / "verify-tx.py")
tx_verifier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tx_verifier)


def fixture():
    transfer = [
        "PIO_D_INIT clocks=1 pio=1 dma=1 echo=1",
        "PIO_D_READY core=1 clk_hz=200000000 divider=200:0 quantization_us=1 irq40=masked",
    ]
    for run in (1, 2):
        for sm in range(4):
            for rx in (0, 1):
                for n in (1, 7, 8, 9, 257):
                    transfer.append(
                        f"PIO_D_FIFO run={run} sm={sm} rx={rx} words={n} count=100 total_words={100*n}"
                        " blocked_min=1000 blocked_max=1002 b_start=1 b_stop=1002 b_max_start=1 b_max_stop=1002"
                        " masked_min=1000 masked_max=1004 m_start=2 m_stop=1003 m_max_start=2 m_max_stop=1005"
                        " min=0 max=10000 min_start=1 min_stop=2 start=1 stop=10000"
                        " progress=0 content=0 guard=0 fdebug=0"
                    )
            transfer.append(
                f"PIO_D_ABORT run={run} sm={sm} count=25 words=257 min=0 max=257 partials=24"
                " min_us=10 max_us=1000 min_start=1 min_stop=12 start=1 stop=1000 reuse=25 guard=0 fdebug=0"
            )
        transfer.append(f"PIO_D_END run={run} pass=1 start=0 end=20000000 stack_free=64 error=None")
    quarantine = [
        "PIO_D_QUARANTINE_READY core=1 clk_hz=200000000",
        "PIO_D_QUARANTINE sm=3 active=1 disabled=1 masked=1 terminal=2147483648 start=1 stop=1000 observed=1002 level=8 fdebug=0"
        " decision=Err(Quarantined(2147483648)) retry=Err(Recovering) held=1 claimed=1 fifo=1",
        "PIO_D_QUARANTINE_END pass=1 error=None",
    ]
    return "\n".join(transfer) + "\n", "\n".join(quarantine) + "\n"


class GateD(unittest.TestCase):
    def test_printk_interleaving(self):
        transfer, quarantine = fixture()
        with contextlib.redirect_stdout(io.StringIO()):
            verifier.verify(transfer, quarantine.replace(
                "QUARANTINE_END pass", "QUARAN[ 54.002] random: crng init\nTINE_END pass"
            ))

    def test_rejects_bad_or_incomplete_evidence(self):
        transfer, quarantine = fixture()
        for old, new in (
            ("count=100", "count=99"),
            ("blocked_min=1000", "blocked_min=999"),
            ("masked_min=1000", "masked_min=999"),
            ("max=10000", "max=10001"),
            ("b_max_start=1", "b_max_start=2"),
            ("min_us=10", "min_us=11"),
            ("progress=0", "progress=1"),
            ("content=0", "content=1"),
            ("guard=0", "guard=1"),
            ("fdebug=0", "fdebug=1"),
            ("reuse=25", "reuse=24"),
            ("held=1", "held=0"),
            ("observed=1002", "observed=1001"),
            ("PIO_D_QUARANTINE_END", "missing"),
        ):
            with self.subTest(new=new), self.assertRaises((AssertionError, KeyError)):
                if old in transfer:
                    verifier.verify(transfer.replace(old, new, 1), quarantine)
                else:
                    verifier.verify(transfer, quarantine.replace(old, new, 1))
        with self.assertRaises(AssertionError):
            verifier.verify(transfer + quarantine, quarantine)

    def test_tx_matrix_rejects_unproven_stop_and_extra_edge(self):
        matrix, disconnect = [], []
        for run in (1, 2):
            for sm in range(4):
                for words in tx_verifier.WORDS:
                    for trial in range(10):
                        matrix.append(
                            f"PIO_TX_ABORT run={run} sm={sm} words={words} trial={trial}"
                            f" marker={0 if words == 257 else trial % 3} entry={0 if words == 257 else trial % 3}"
                            f" queued={1 if words == 257 else 1 + trial % 3}"
                            " start=1 stop=7 terminal=1073741824 prefix=1 en=128 status=0"
                            " channel=7 capacity=16 reopens=1 pulls=0 quiet=100 empty=0 reuse_words=1"
                            " sar=104 source=100 guard=0 fdebug=0 late=0 reuse=1"
                        )
                for capacity in (8, 16):
                    for trial in range(50):
                        matrix.append(
                            f"PIO_TX_FULL run={run} sm={sm} capacity={capacity} trial={trial}"
                            f" entry={capacity} marker={capacity} queued={capacity}"
                            " channel=0 words=257 en=1 status=0 start=1 stop=213 terminal=1073741824"
                            " sar=104 source=100 reopens=1 pulls=24 quiet=100 reclaim_quiet=100"
                            " empty=0 reuse_words=7 guard=0 fdebug=0 late=0 reuse=1"
                        )
            for autopull in (0, 1):
                disconnect.append(
                    f"PIO_TX_RESTART run={run} sm=0 autopull={autopull} osr_checked={autopull}"
                    " start=1 stop=214 terminal=1073741824"
                    " pulls=24 reopens=0 stale=29 entry=21 pc=21 empty=0 observed=1000"
                    " echo=42 expected=42 refused=1 edges=0 guard=0 fdebug=0 reuse=1"
                )
            for kind, count in (("ref", 8), ("cal", 16), ("tx", 8)):
                for up in (0, 1):
                    if kind == "ref" and up:
                        continue
                    for trial in range(count):
                        disconnect.append(
                            f"PIO_S1 run={run} kind={kind} up={up} trial={trial} safe=1 level={up}"
                            f" pad={136 if up else 132} oe=32768 ctrl=0 edges={0 if up else 1048576}"
                            f" rise_lo=0 rise_hi=1 od_lo={579 if kind == 'ref' else 20}"
                            f" od_hi={580 if kind == 'ref' else 21} pulls={24 if kind == 'tx' else 0}"
                            f" reached=24 observed=1024 active={int(kind == 'tx')} order={int(kind == 'tx')}"
                            " terminal=1073741824"
                            " cancel_lo=20 cancel_hi=45"
                        )
            end = f"PIO_TX_END run={run} pass=1 start=0 end=29 error=None"
            matrix.append(end)
            disconnect.append(end)

        def seal(output):
            sequenced, sequence = [], 0
            for line in output.splitlines():
                if line.startswith(("PIO_TX_ABORT ", "PIO_TX_FULL ")):
                    line += f" seq={sequence}"
                    line += f" sum={tx_verifier.matrix_checksum(line)}"
                    sequence += 1
                if line.startswith("PIO_TX_END "):
                    sequence = 0
                sequenced.append(line)
            return "\n".join(sequenced)

        payload = "\n".join(matrix)
        disconnect = "\n".join(disconnect)
        good = seal(payload)
        with contextlib.redirect_stdout(io.StringIO()):
            tx_verifier.verify(disconnect, good)
            with self.assertRaises(AssertionError):
                tx_verifier.verify(disconnect, good.replace("prefix=1", "prefix=2", 1))
            with self.assertRaises(AssertionError):
                tx_verifier.verify(disconnect, "\n".join(good.splitlines()[1:]))
            with self.assertRaises(AssertionError):
                tx_verifier.verify(disconnect.replace("end=29", "end=29999971", 1), good)
            for old, new in (
                ("terminal=1073741824", "terminal=2147483648"),
                ("stop=7", "stop=1001"),
                ("prefix=1", "prefix=2"),
                ("pulls=24", "pulls=0"),
                ("reclaim_quiet=100", "reclaim_quiet=99"),
                ("refused=1", "refused=0"),
                ("echo=42", "echo=0"),
                ("reuse=1", "reuse=0"),
                ("kind=tx up=0 trial=0 safe=1 level=0 pad=132 oe=32768 ctrl=0 edges=1048576",
                 "kind=tx up=0 trial=0 safe=1 level=0 pad=132 oe=32768 ctrl=0 edges=3145728"),
                ("active=1 order=1", "active=1 order=0"),
            ):
                with self.subTest(new=new), self.assertRaises(AssertionError):
                    if old in payload:
                        tx_verifier.verify(disconnect, seal(payload.replace(old, new, 1)))
                    else:
                        tx_verifier.verify(disconnect.replace(old, new, 1), good)


if __name__ == "__main__":
    unittest.main()
