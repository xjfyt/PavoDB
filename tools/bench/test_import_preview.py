import unittest

from bench import Failure
from import_preview import CASES, validate
from workload_report import signature


class ImportPreview(unittest.TestCase):
    def test_missing_reordered_changed_and_partial_cases(self):
        spec = signature("small", "uniform")
        cases = []
        for name, size, added, unchanged, error in CASES:
            case = dict(case=name, rows=size)
            if isinstance(error, str):
                case["error"] = name
            else:
                first = (dict(group=error[0], row=error[1], stage="import", message="x")
                         if error else None)
                case.update(elapsedMs=0, steps=0, budgetBytes=0, rejected=int(bool(error)),
                            status="rejected" if error else "ready", inserted=added, updated=0,
                            unchanged=unchanged, firstRejection=first)
            cases.append(case)
        report = dict(format=1, nodes=10000, edges=100000, auditSteps=120000,
                      auditMs=1, auditBudgetBytes=2000000, position=0, cases=cases)
        validate(report, spec)
        for changed in [dict(position=1), dict(cases=cases[:-1]), dict(cases=cases[::-1]),
                        dict(cases=[dict(cases[0], unchanged=True)] + cases[1:]),
                        dict(auditSteps=123), dict(auditMs=float("nan"))]:
            with self.assertRaises(Failure):
                validate(dict(report, **changed), spec)
        cases[8]["firstRejection"]["row"] = 1
        with self.assertRaises(Failure):
            validate(report, spec)
