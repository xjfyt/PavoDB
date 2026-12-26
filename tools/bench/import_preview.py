"""Check a bounded disk import preview on a closed, indexed K0 fixture."""
import math

from bench import require
from profile_sessions import driver, fixture, measured, natural
from workload_report import exact


# Input order is part of the workload. On rejection no earlier insert survives.
CASES = [
    ("existing", 1, 0, 1, None), ("nodes", 4095, 4095, 0, None),
    ("same-batch", 4096, 4096, 0, None), ("over-limit", 4097, 0, 0, ("batch", None)),
    ("missing-tail", 4096, 0, 0, ("edge", 1)), ("parallel", 1, 0, 0, ("edge", 1)),
    ("self", 1, 0, 1, None), ("correction", 1, 0, 0, ("node", 1)),
    ("duplicate-tail", 4096, 0, 0, ("node", 4096)), ("edges", 4096, 4096, 0, None),
    ("budget", 4096, 0, 0, "budget"), ("cancelled", 4096, 0, 0, "cancelled"),
]


def duration(value):
    require(type(value) in (int, float) and math.isfinite(value) and value >= 0,
            "invalid preview duration")


def validate(data, spec):
    exact([data[k] for k in ("format", "nodes", "edges", "position")],
          [1, spec["nodes"], spec["edges"], 0], "unchanged fixture and receipt")
    duration(data["auditMs"])
    require(natural(data["auditSteps"], "audit steps") >= spec["nodes"] + spec["edges"]
            and natural(data["auditBudgetBytes"], "audit bytes") > 0, "missing audit")
    exact(len(data["cases"]), len(CASES), "preview workload size")
    for actual, (name, rows, inserted, unchanged, error) in zip(data["cases"], CASES):
        exact([actual["case"], actual["rows"]], [name, rows], "case and input size")
        if isinstance(error, str):
            exact(actual, {"case": name, "rows": rows, "error": error}, "failed request")
            continue
        duration(actual["elapsedMs"])
        require(natural(actual["steps"], "preview steps") <= 2000000
                and natural(actual["budgetBytes"], "preview bytes") <= 128 * 2**20,
                "preview exceeded budget")
        exact([actual[k] for k in ("status", "inserted", "updated", "unchanged", "rejected")],
              ["rejected" if error else "ready", inserted, 0, unchanged, int(bool(error))], name)
        first = actual["firstRejection"]
        if error:
            exact([first["group"], first["row"]], list(error), "rejected row")
            require(all(type(first[k]) is str and first[k] for k in ("stage", "message")),
                    "missing rejection diagnostic")
        else:
            exact(first, None, "unexpected rejection")


def run(args, report):
    report.update(planned=len(CASES), verified=0)
    with fixture(args, report, 512) as (spec, worker, source, tmp):
        data = measured(report, [worker, source], tmp)
        validate(data, spec)
        report["verified"] = len(CASES)


if __name__ == "__main__":
    raise SystemExit(driver(__doc__, __file__, "disk_import", run))
