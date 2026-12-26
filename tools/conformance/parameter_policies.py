"""Compare parameter binding policies independently of the 40 M1 cases."""
import argparse
import hashlib
import json
import platform
from dataclasses import asdict, replace
from pathlib import Path

from cases import Step, T, V, count, ids, op, sql
from run import BASE, PY, VERSIONS, compare, encoded, fingerprint, replay

SUITE = "parameter-policies-v1"
POLICIES = ("strict", "null")


def scalar(query, columns, samples):
    """One query is rebound in order. None omits params, {} sends an empty map."""
    steps = []
    for params, expected in samples:
        request = dict(op="execute", query=query)
        if params is not None:
            request["params"] = params
        if isinstance(expected, str):
            steps.append(Step(request, errors=(expected,)))
        else:
            steps.append(Step(request, columns=columns, rows=(expected,)))
    return query, steps


def controls():
    return {
        "all-bound": scalar("RETURN $x AS a, $y AS b", ("a", "b"), [
            ({"x": 17, "y": 20}, (17, 20)), ({"x": 0, "y": -1}, (0, -1)),
        ]),
        "repeat-bound": scalar("RETURN $x AS first, $x AS second", ("first", "second"), [
            ({"x": 42}, (42, 42)), ({"x": False}, (False, False)), ({"x": "hi"}, ("hi", "hi")),
        ]),
        "explicit-null": scalar("RETURN $x IS NULL AS flag", ("flag",), [
            ({"x": None}, (True,)), ({"x": 1}, (False,)), ({"x": None}, (True,)),
        ]),
    }


def boundaries(policy):
    strict = policy == "strict"

    def absent(*values):
        return "bind" if strict else values

    create = "CREATE (:V {id:$missing})"
    update = "MATCH (v:V {id:1}) SET v.note=$x"

    def read(note):
        return sql("MATCH (v:V) RETURN v.note AS note", ["note"], [[note]])

    return {
        "primary-key": (create, [
            V, sql(create, errors=("bind" if strict else "constraint",)), count(0),
            sql(create, params={"missing": None}, errors=("constraint",)), count(0),
            sql(create, params={"missing": 17}), ids(17),
        ]),
        "nullable-update": (update, [
            T, sql("CREATE (:V {id:1, note:'saved'})"),
            sql(update, errors=("bind",) if strict else ()), read("saved" if strict else None),
            sql(update, params={"x": "restored"}), read("restored"),
            sql(update, params={"x": None}), read(None),
        ]),
        "is-null": scalar("RETURN $x IS NULL AS flag, '$x' AS literal", ("flag", "literal"), [
            (None, absent(None, "$x")), ({}, absent(None, "$x")),
            ({"x": None}, (True, "$x")), ({"x": 42}, (False, "$x")), (None, absent(None, "$x")),
        ]),
        "fallback": scalar("RETURN coalesce($x,'fallback') AS picked", ("picked",), [
            (None, absent(None)), ({"x": None}, ("fallback",)), ({"x": ""}, ("",)),
        ]),
        "unused": scalar("RETURN 7 AS value", ("value",), [
            ({"extra": 42}, (7,)), ({"extra": None}, (7,)),
        ]),
        "extra": scalar("RETURN $x AS used", ("used",), [
            ({"x": 17, "extra": 4}, (17,)), ({"x": 23}, (23,)),
        ]),
        "partial": scalar("RETURN $x AS a, $y AS b", ("a", "b"), [
            ({"x": 17}, absent(17, None)), ({"y": 20}, absent(None, 20)),
            ({"x": 3, "y": None}, (3, None)), ({"x": 8, "y": 9}, (8, 9)),
        ]),
        "repeat": scalar("RETURN $x AS first, $x AS second", ("first", "second"), [
            ({"x": 42}, (42, 42)), ({"x": False}, (False, False)), (None, absent(None, None)),
            ({"x": "hi"}, ("hi", "hi")), ({"x": None}, (None, None)),
        ]),
        "repeat-expressions": scalar(
            "RETURN $x IS NULL AS flag, coalesce($x,'fallback') AS picked", ("flag", "picked"), [
                (None, absent(None, None)), ({"x": None}, (True, "fallback")),
                ({"x": "ok"}, (False, "ok")),
            ]),
        "repeat-add": scalar("RETURN $x + $x AS doubled", ("doubled",), [
            (None, absent(None)), ({"x": None}, (None,)), ({"x": 7}, (14,)),
        ]),
    }


def scripts(policy, query, steps):
    opening = op("open")
    if policy == "null":
        opening.request["missingParametersAsNull"] = True
    direct = [opening, *steps, op("close")]
    # Every replay starts a new runner. Its first prepared handle is 1.
    # DDL and state checks remain direct, only the query under test is prepared.
    prepared = [opening]
    ready = False
    for step in steps:
        if step.request["query"] == query:
            if not ready:
                prepared.append(Step(dict(op="prepare", query=query)))
                ready = True
            request = dict(step.request, handle=1)
            del request["query"]
            step = replace(step, request=request)
        prepared.append(step)
    prepared.extend([Step(dict(op="closePrepared", handle=1)), op("close")])
    return dict(direct=direct, prepared=prepared)


def compare_sequence(steps, replies):
    """Keep later mismatches, including read-backs after a rejected write."""
    status, reason = compare(steps, replies)
    differences = []
    for i, (step, reply) in enumerate(zip(steps, replies), 1):
        outcome, detail = compare([step], [reply], first_id=i)
        if outcome != "pass":
            expected = step.errors[0] if step.errors else step.rows if step.columns else "success"
            observed = reply
            if isinstance(reply, dict):
                if reply.get("ok") is False:
                    observed = reply.get("stage")
                elif reply.get("ok") is True:
                    observed = reply.get("rows") if step.columns or reply.get("rows") else "success"
            differences.append(dict(id=i, params=step.request.get("params", "omitted"),
                                    expected=expected, observed=observed, reason=detail))
    return dict(status=status, reason=reason, differences=differences)


def candidate(runner, steps, timeout):
    result = replay([runner], steps, timeout)
    if result["status"] != "pass" and "replies" in result:
        result.update(compare_sequence(steps, result["replies"]))
    if result["status"] == "pass":
        for step, reply in zip(steps, result["replies"]):
            if step.request["op"] == "prepare":
                if type(reply.get("handle")) is not int or reply["handle"] != 1:
                    result.update(status="difference", reason="expected first prepared handle 1")
            if reply["ok"] and reply.get("inTransaction") is not False:
                result.update(status="difference", reason="expected autocommit outside a transaction")
    return result


def reference(name, plans, timeout):
    # Replay one unmodified request stream. Only the candidate opts into
    # missingParametersAsNull. Both sets of assertions use these same replies.
    direct = {p: plans[p]["direct"] for p in POLICIES}
    steps = direct["strict"]
    if [s.request for s in steps[1:]] != [s.request for s in direct["null"][1:]]:
        raise ValueError("policy inputs differ")
    command = [PY, "-X", "utf8", str(BASE / "reference.py"), name]
    result = replay(command, steps, timeout, reference=True)
    if "replies" not in result:
        return result
    replies = result["replies"]
    opened = replies[0] if replies and isinstance(replies[0], dict) else {}
    if (opened.get("engine") != name or opened.get("packageVersion") != VERSIONS[name]
            or str(opened.get("version")).lstrip("v") != VERSIONS[name]):
        result.update(status="blocked", reason="reference did not confirm its pinned version")
        return result
    checks = {policy: compare_sequence(expected, replies) for policy, expected in direct.items()}
    return dict(status="complete", checks=checks, replies=replies, ms=result["ms"])


def fixtures():
    for name, control in controls().items():
        yield name, "control", {p: scripts(p, *control) for p in POLICIES}
    groups = {p: boundaries(p) for p in POLICIES}
    for name in groups["strict"]:
        yield name, "boundary", {p: scripts(p, *groups[p][name]) for p in POLICIES}


def check(runner, references, timeout):
    cases, inputs = {}, {}
    for name, kind, plans in fixtures():
        inputs[name] = {"kind": kind}
        for policy, routes in plans.items():
            inputs[name][policy] = {r: [asdict(s) for s in steps] for r, steps in routes.items()}
        candidates = {p: {route: candidate(runner, steps, timeout)
                          for route, steps in routes.items()} for p, routes in plans.items()}
        baselines = {engine: reference(engine, plans, timeout) for engine in references}
        cases[name] = dict(candidate=candidates, reference=baselines)
    return dict(suite=SUITE, suiteSha256=hashlib.sha256(encoded(inputs).encode()).hexdigest(),
                runnerSha256=fingerprint(runner), python=platform.python_version(),
                system=platform.system(), versions={e: VERSIONS[e] for e in references},
                inputs=inputs, cases=cases)


def summarize(report):
    failed = False
    print(report["suite"], *(f"{k} {v}" for k, v in report["versions"].items()))
    for name, case in report["cases"].items():
        print("正对照" if report["inputs"][name]["kind"] == "control" else "边界", name)
        for policy in POLICIES:
            checks = dict(case["candidate"][policy])
            for engine, baseline in case["reference"].items():
                checks[engine] = baseline.get("checks", {}).get(policy, baseline)
            print(" ", policy, *(f"{k}={v['status']}" for k, v in checks.items()))
            for route, result in checks.items():
                if result["status"] != "pass":
                    failed = True
                    if result.get("differences"):
                        diff = result["differences"][0]
                        print(f"    {route} #{diff['id']} params={encoded(diff['params'])}",
                              f"预期 {encoded(diff['expected'])}，实测 {encoded(diff['observed'])}")
                    else:
                        print("   ", route, result.get("reason", "")[:150])
    return int(failed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--reference", choices=VERSIONS, nargs="+", default=[])
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=20, help="seconds per engine and case")
    args = parser.parse_args()
    if not args.runner.is_file() or args.timeout <= 0 or args.report.exists():
        parser.error("supply an existing runner, positive timeout and new report path")
    report = check(args.runner.resolve(), args.reference, args.timeout)
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, ensure_ascii=False, indent=2, allow_nan=False)
    raise SystemExit(summarize(report))
