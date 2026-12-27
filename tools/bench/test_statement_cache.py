import unittest

from bench import Failure
from statement_cache import validate_case


def sample():
    def run(mode):
        stats = dict(entries=16, bytes=8000, maxEntries=16, maxBytes=2**20,
                     hits=0, misses=288, evictions=272, skipped=0)
        return dict(mode=mode, firstNs=10, fillNs=[8] * 31,
                    steadyNs=[5 if mode == "plain" else 6] * 244 + [40] * 12,
                    cache=None if mode == "plain" else stats,
                    recovery={key: dict(stage="cancelled" if key == "cancel" else "budget",
                                        usage=[3, 40], nextNs=8, warmNs=[7] * 32)
                              for key in ("cancel", "steps", "bytes")})

    return dict(runs=[run(m) for m in ["plain", "cached", "cached", "plain"] * 3],
                replay=dict(calls=288, usage=[1152, 20160]))


class StatementCacheReport(unittest.TestCase):
    def test_first_recovery_and_steady_reads_have_separate_populations(self):
        result = validate_case("rotate32", sample())
        self.assertEqual(result["cached"]["firstNs"]["n"], 6)
        self.assertEqual(result["plain"]["reusedNs"]["cancel"]["n"], 6)
        self.assertEqual(result["plain"]["warmNs"]["cancel"], dict(n=192, p50=7, p95=7, max=7))
        self.assertEqual(result["cached"]["steadyNs"], dict(n=1536, p50=6, p95=6, max=40))
        self.assertEqual(result["fasterPairs"], 0)

    def test_allow_quantization_but_reject_an_unmeasurable_median(self):
        case = sample()
        run = case["runs"][1]
        run["steadyNs"][:127] = [0] * 127
        run["recovery"]["steps"]["warmNs"][0] = 0
        self.assertEqual(validate_case("rotate32", case)["fasterPairs"], 0)
        run["steadyNs"][127] = 0
        with self.assertRaises(Failure):
            validate_case("rotate32", case)

    def test_rejects_incomplete_pairs_changed_costs_or_false_hits(self):
        for tamper in [lambda runs: runs.pop(), lambda runs: runs[0]["steadyNs"].pop(),
                       lambda runs: runs[-1]["fillNs"].pop(),
                       lambda runs: runs[1].update(steadyNs=[0] * 256),
                       lambda runs: runs[2]["recovery"]["cancel"].pop("warmNs"),
                       lambda runs: runs[3]["recovery"]["bytes"]["warmNs"].pop(),
                       lambda runs: runs[4]["recovery"]["steps"].update(warmNs=[0] * 32),
                       lambda runs: runs[2].update(mode="plain"),
                       lambda runs: runs[1]["cache"].update(hits=1, misses=287),
                       lambda runs: runs[1]["cache"].update(bytes=2**20 + 1),
                       lambda runs: runs[2]["recovery"]["cancel"].update(stage="budget"),
                       lambda runs: runs[0]["recovery"]["steps"].update(usage=[2, 40]),
                       lambda runs: runs[2]["recovery"]["bytes"].update(nextNs=True)]:
            case = sample()
            tamper(case["runs"])
            with self.subTest(tamper=tamper), self.assertRaises(Failure):
                validate_case("rotate32", case)
