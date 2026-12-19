"""Versioned, independently asserted K0 probes separate from the M1 matrix."""
from cases import sql


SCALARS = [
    ("quant-empty", "[all(x IN [] WHERE x), any(x IN [] WHERE x), "
                    "none(x IN [] WHERE x), single(x IN [] WHERE x)]", [True, False, True, False]),
    ("quant-null", "any(x IN null WHERE x = 4)", None),
    ("quant-unknown", "single(x IN [null,1] WHERE x = 1)", None),
    ("quant-decisive", "single(x IN [1,null,1] WHERE x = 1)", False),
    ("quant-nested", "all(xs IN [[1,0],[0,1]] WHERE any(x IN xs WHERE x = 1))", True),
    ("quant-select", "none(x IN [null,7] WHERE x IS NULL)", False),
    ("quant-short", "any(x IN [1,0] WHERE 1/x > 0)", True),
    ("quant-map", "all(x IN [{n:2},{n:3}] WHERE x.n > 1)", True),
    ("map-null", "{x:null} = {x:null}", None),
    ("map-key", "{x:null} = {y:null}", False),
    ("list-lookup", "[[1], [9]][-1][0]", 9),
    ("list-bounds", "[3,4,5][-3..-1]", [3, 4]),
    ("list-null", "[1,2][null..]", None),
]


def scalar_probes():
    return [(name, "RETURN " + expr + " AS k", [[expected]]) for name, expr, expected in SCALARS]


def cases():
    return {name: [sql(query, ["k"], rows)] for name, query, rows in scalar_probes()}
