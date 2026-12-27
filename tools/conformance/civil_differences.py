"""Check unzoned civil differences with Python calendar arithmetic and integer nanoseconds."""
import argparse
import calendar
from datetime import date, timedelta
import hashlib
import json
from pathlib import Path
import random
import sys

from cases import op, sql
from run import encoded, fingerprint, replay


NS = 10**9
DAY = 86400 * NS
SEED = 12272026
PAIRS = 2048
COLUMNS = ("s.seconds", "s.nanosecondsOfSecond", "m.months", "d.days",
           "v.months", "v.days", "v.seconds", "v.nanosecondsOfSecond")
QUERY = """WITH localdatetime($a) AS a, localdatetime($b) AS b
WITH duration.inSeconds(a,b) AS s, duration.between(a,b) AS v,
     duration.inDays(a,b) AS d, duration.inMonths(a,b) AS m
RETURN """ + ", ".join(COLUMNS)


def day_index(day):
    # Python dates start at 0001-01-01. Insert the leap year 0000, whose
    # month lengths repeat in 2000, and number its first day zero.
    year, month, number = day
    if year == 0:
        return (date(2000, month, number) - date(2000, 1, 1)).days
    return date(*day).toordinal() + 365


def date_at(index):
    if index < 366:
        day = date(2000, 1, 1) + timedelta(days=index)
        return 0, day.month, day.day
    day = date.fromordinal(index - 365)
    return day.year, day.month, day.day


def iso(day, nanos):
    year, month, number = day
    hour, rem = divmod(nanos, 3600 * NS)
    minute, rem = divmod(rem, 60 * NS)
    second, fraction = divmod(rem, NS)
    return f"{year:04}-{month:02}-{number:02}T{hour:02}:{minute:02}:{second:02}.{fraction:09}"


def expected(a, b):
    start, first = a
    end, last = b
    elapsed = (day_index(end) - day_index(start)) * DAY + last - first
    # Whole days truncate toward zero. Seconds and the nonnegative
    # fractional component use Euclidean division, even before the start.
    days = (abs(elapsed) // DAY) * (-1 if elapsed < 0 else 1)
    day = date_at(day_index(start) + days)
    months = (day[0] - start[0]) * 12 + day[1] - start[1]
    if months > 0 and day[2] < start[2]:
        months -= 1
    elif months < 0 and day[2] > start[2]:
        months += 1
    year, month = divmod(start[0] * 12 + start[1] - 1 + months, 12)
    moved = year, month + 1, min(start[2], calendar.monthrange(year, month + 1)[1])
    return [*divmod(elapsed, NS), months, days, months, day_index(day) - day_index(moved),
            *divmod(elapsed - days * DAY, NS)]


def sample(rng):
    year = rng.choice([0, 1, 4, 100, 400, 1600, 1700, 1800, 1900, 2000, 2024,
                       9998, 9999, rng.randrange(10000)])
    month = rng.choice([1, 2, 3, 12, rng.randrange(1, 13)])
    last = calendar.monthrange(year, month)[1]
    number = rng.choice([1, last, last - 1, rng.randrange(1, last + 1)])
    cutoff = 22 * 3600 * NS
    nanos = rng.choice([0, 1, DAY - 1, DAY - 2, cutoff, cutoff + NS - 1,
                        cutoff + NS, rng.randrange(DAY)])
    return (year, month, number), nanos


def endpoints():
    rng = random.Random(SEED)
    for i in range(PAIRS):
        a, b = sample(rng), sample(rng)
        if i % 3 == 0:
            b = (9999, 12, 31), b[1]
        if i % 5 == 0:
            a = (9999, 12, 30), a[1]
        if i % 19 == 0:
            b = a
        yield a, b
        yield b, a


def check(runner):
    identity = fingerprint(runner)
    steps = [op("open")]
    checksum = hashlib.sha256()
    for a, b in endpoints():
        params = {"a": iso(*a), "b": iso(*b)}
        row = expected(a, b)
        checksum.update((encoded([params, row]) + "\n").encode())
        steps.append(sql(QUERY, COLUMNS, [row], params=params))
    steps.append(op("close"))
    if len(steps) != 2 * PAIRS + 2:
        raise ValueError("missing civil difference cases")
    result = replay([runner], steps, 120)
    if identity != fingerprint(runner):
        raise ValueError("runner changed during replay")
    return dict(format=1, seed=SEED, runnerSha256=identity, casesSha256=checksum.hexdigest(),
                queries=2 * PAIRS, status=result["status"], reason=result.get("reason", ""))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    try:
        with args.report.open("x", encoding="utf-8") as out:
            report = check(args.runner.resolve(strict=True))
            print(json.dumps(report, allow_nan=False, indent=2), file=out)
    except (OSError, ValueError) as exc:
        print("incomplete:", exc, file=sys.stderr)
        return 2
    print(report["status"], report["queries"], report["reason"])
    return int(report["status"] != "pass")


if __name__ == "__main__":
    sys.exit(main())
