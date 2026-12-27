"""Decode one reportable worker result without silently replacing fields."""
import json
import math


# The report writer wraps these fixed-shape records in several more objects.
# Reject deep input here, before an encoder can fail halfway through a report.
MAX_DEPTH = 128


def _check(value, depth=0):
    if isinstance(value, (dict, list)):
        if depth >= MAX_DEPTH:
            raise ValueError("worker JSON nesting too deep")
        for item in value.values() if isinstance(value, dict) else value:
            _check(item, depth + 1)
    elif isinstance(value, str):
        value.encode("utf-8")  # Reject unpaired surrogates accepted by json.loads.
    elif isinstance(value, float) and not math.isfinite(value):
        raise ValueError("non-finite worker number")


def read_object(raw):
    def unique(pairs):
        obj = {}
        for name, value in pairs:
            name.encode("utf-8")
            if name in obj:
                raise ValueError("duplicate JSON key")
            obj[name] = value
        return obj

    text = raw.decode("utf-8") if isinstance(raw, bytes) else raw
    try:
        data = json.loads(text, object_pairs_hook=unique)
        if not isinstance(data, dict):
            raise ValueError("expected a JSON object")
        _check(data)
    except RecursionError as exc:
        raise ValueError("worker JSON nesting too deep") from exc
    return data
