"""Round-trip typed temporal JSON through two independent runner processes."""
import argparse
import json
from pathlib import Path

from cases import op, sql
from run import fingerprint, replay


# Only these trusted names appear in queries. Values received from the first
# process cross the boundary as parameters without a host datetime conversion.
SAMPLES = (
    ("date", "2024-02-29"),
    ("localtime", "23:59:58.000000007"),
    ("time", "00:03:02.123456789-05:30"),
    ("localdatetime", "2001-06-01T02:03:04.123456789"),
    ("datetime", "2024-11-03T01:30-04:00[America/New_York]"),
    ("datetime", "2024-11-03T01:30-05:00[America/New_York]"),
    ("datetime", "1969-12-31T23:59:59.999999999Z"),
    ("duration", "P-1Y-3M9DT-2H-58M-0.000000001S"),
)


def statement(kind, iso, value):
    return sql(f"RETURN {kind}($iso) AS k", ["k"], [[value]], params={"iso": iso})


def check(runner):
    begin = [op("open")]
    for kind, iso in SAMPLES:
        expected = {"_pavoTemporal": kind, "iso": iso}
        begin.append(statement(kind, iso, expected))
    begin.append(op("close"))
    result = dict(format=1, runnerSha256=fingerprint(runner), ok=False)
    first = replay([runner], begin, 20)
    result["export"] = first
    if first["status"] != "pass":
        return result
    end = [op("open")]
    for (kind, iso), reply in zip(SAMPLES, first["replies"][1:-1], strict=True):
        value = reply["rows"][0][0]
        if value != {"_pavoTemporal": kind, "iso": iso}:
            return result
        end.append(statement(kind, value["iso"], value))
    end.append(op("close"))
    result["import"] = replay([runner], end, 20)
    result["ok"] = result["import"]["status"] == "pass"
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", type=Path, required=True)
    cli.add_argument("--report", type=Path, required=True)
    args = cli.parse_args()
    report = check(args.runner.resolve(strict=True))
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, ensure_ascii=False, allow_nan=False, indent=2)
    print("pass" if report["ok"] else "fail", len(SAMPLES), "samples")
    raise SystemExit(int(not report["ok"]))
