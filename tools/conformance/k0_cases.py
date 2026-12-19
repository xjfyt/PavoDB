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


CONTAINERS = [
    ("append-before-membership", "[1]+2 IN [3]+4", False),
    ("concat-before-membership", "[1]+[2] IN [3]+[4]", False),
    ("arithmetic-before-membership", "1+2*3 IN [7]=true", True),
    ("parenthesized-membership", "[1]+(2 IN [3])+4", [1, False, 4]),
    ("arithmetic-before-null", "1+null IS NULL", True),
    ("concat-before-pattern", "'a'+'b' STARTS WITH 'ab'", True),
    ("integer-decimal", "toInteger('1.7')", 1),
    ("integer-sign", "toInteger('-2.9')", -2),
    ("integer-exponent", "toInteger('-1.23e1')", -12),
    ("integer-exact", "toInteger('9007199254740993.9')", 9007199254740993),
    ("integer-mixed", "[x IN ['2','2.9','bad'] | toInteger(x)]", [2, 2, None]),
    ("property-map", "properties({a:1,b:null})", {"a": 1, "b": None}),
]


SUBQUERIES = [
    ("exists-edge", "MATCH (a:PavoProbe) WHERE EXISTS { MATCH (a)-[:PAVO_LINK]->(b) "
                    "WHERE b.id=2 } RETURN a.id AS k", [[1]]),
    ("anti-join", "MATCH (a:PavoProbe) WHERE NOT EXISTS { (a)-[:PAVO_LINK]->() } "
                  "RETURN a.id AS k", [[3], [4]]),
    ("count-parallel", "MATCH (a:PavoProbe) RETURN COUNT { MATCH (a)-[:PAVO_LINK]->() } "
                       "AS k", [[2], [1], [0], [0]]),
    ("count-path", "RETURN COUNT { MATCH p=(:PavoProbe {id:1})-[:PAVO_LINK*1..2]->() "
                   "WHERE length(p)=2 } AS k", [[2]]),
    ("exists-key", "RETURN EXISTS { MATCH (:PavoProbe {id:9}) } AS k", [[False]]),
    ("exists-projection", "MATCH (a:PavoProbe) WITH a, EXISTS { (a)-[:PAVO_LINK]->() } AS ok "
                          "WHERE ok RETURN a.id AS k", [[1], [2]]),
    ("exists-optional", "MATCH (a:PavoProbe) OPTIONAL MATCH (a)-[:PAVO_LINK]->(b) "
                        "WHERE EXISTS { (b)-[:PAVO_LINK]->() } RETURN b.id AS k",
                        [[2], [2], [None], [None], [None]]),
    ("count-aggregate", "MATCH (a:PavoProbe) RETURN sum(COUNT { (a)-[:PAVO_LINK]->() }) AS k",
                        [[3]]),
]


AGGREGATES = [
    ("empty-count", "UNWIND [] AS x RETURN count(x)>0 AS k", [[False]]),
    ("null-average", "UNWIND [null,null] AS x RETURN avg(x)-1 AS k", [[None]]),
    ("null-or-empty", "UNWIND [] AS x RETURN size(collect(DISTINCT x)) AS k", [[0]]),
    ("ordinal-sum", "UNWIND [3,1,null,3] AS x RETURN sum(DISTINCT x)+count(x) AS k", [[7]]),
    ("group-keys", "UNWIND [1,1,2] AS x WITH x AS key, x+count(*) AS n, x+sum(x) AS total "
                   "RETURN [key,n,total] AS k", [[[1,3,3]], [[2,3,4]]]),
    ("ordered-aggregate", "UNWIND [1,1,2] AS x WITH x, count(*) AS n "
                          "ORDER BY count(*)+1 DESC LIMIT 1 RETURN x AS k", [[1]]),
    ("iterated-collect", "UNWIND [1,1,2,null] AS x RETURN size([y IN collect(x) "
                         "WHERE y>1]) AS k", [[1]]),
    ("quantified-collect", "UNWIND [1,2] AS x RETURN all(ok IN collect(x>0) WHERE ok) AS k",
                           [[True]]),
]


DISTINCT = [
    ("count-distinct", "UNWIND [3,null,1,3,null] AS n RETURN count(DISTINCT n) AS k", [[2]]),
    ("count-empty", "UNWIND [] AS n RETURN count(DISTINCT n) AS k", [[0]]),
    ("sum-distinct", "UNWIND [2,null,2,4,3] AS n RETURN sum(DISTINCT n) AS k", [[9]]),
    ("average-distinct", "UNWIND [2,2,4,3] AS n RETURN avg(DISTINCT n) AS k", [[3.0]]),
    ("distinct-numbers", "UNWIND [1,1.0,2] AS n RETURN count(DISTINCT n) AS k", [[2]]),
    ("distinct-lists", "UNWIND [[1,null],[1.0,null],[2]] AS n "
                       "RETURN count(DISTINCT n) AS k", [[2]]),
]


RANGES = [
    ("range-page", "UNWIND range(1,5000) AS n WITH n LIMIT 5 RETURN sum(n) AS k", [[15]]),
    ("range-skip", "UNWIND range(20,0,-2) AS n RETURN n AS k SKIP 2 LIMIT 2", [[16], [14]]),
    ("range-empty", "UNWIND range(1,10,-1) AS n RETURN n AS k LIMIT 2", []),
    ("range-order", "UNWIND range(1,10) AS n RETURN n AS k ORDER BY k DESC LIMIT 1", [[10]]),
]


PATHS = [
    ("null-start", "WITH null AS a OPTIONAL MATCH p=(a)-[r]->() "
                   "RETURN [nodes(p),relationships(p),length(p)] AS k", [[[None, None, None]]]),
    ("null-end", "WITH null AS b OPTIONAL MATCH (a:PavoProbe)-[:PAVO_LINK]->(b) "
                 "RETURN a.id AS k", [[None]]),
    ("null-required", "WITH null AS a MATCH p=(a)-[r]->() RETURN count(p) AS k", [[0]]),
    ("missing-path", "MATCH (a:PavoProbe {id:4}) OPTIONAL MATCH p=(a)-[:PAVO_LINK]->() "
                     "RETURN [a.id,length(p)] AS k", [[[4, None]]]),
    ("parallel-path", "MATCH p=(a:PavoProbe {id:1})-[:PAVO_LINK]->(b)-[:PAVO_LINK]->(c) "
                      "RETURN [n IN nodes(p) | n.id] AS k", [[[1, 2, 3]], [[1, 2, 3]]]),
    ("filtered-path", "MATCH (a:PavoProbe) OPTIONAL MATCH p=(a)-[:PAVO_LINK]->(b) "
                      "WHERE b.id=3 RETURN [a.id,length(p)] AS k",
                      [[[1, None]], [[2, 1]], [[3, None]], [[4, None]]]),
]


NUMERIC = [
    ("hex-negative", "-0x1e2", -482),
    ("octal", "0o755", 493),
    ("power-left", "2 ^ 3 ^ 2", 64.0),
    ("power-sign", "-3 ^ 2", 9.0),
    ("power-multiply", "2 * 3 ^ 2", 18.0),
]


LISTS = [
    ("list-select", "[x IN [0,1,2] WHERE x > 0 | 4 / x]", [4, 2]),
    ("list-null-input", "[x IN null | x]", None),
    ("list-filter", "[x IN [null,true,false] WHERE x]", [True]),
    ("list-nested", "[x IN [[0,1],[2]] | [x IN x WHERE x>0 | x*x]]", [[1], [4]]),
    ("list-prepend", "4 + [1,2]", [4, 1, 2]),
    ("list-append", "[1,2] + 3", [1, 2, 3]),
    ("list-concat", "[[1]] + [[2],[3]]", [[1], [2], [3]]),
    ("list-concat-null", "[1] + null", None),
    ("sample-range", "all(x IN [y IN range(1,32) | rand()] WHERE x >= 0 AND x < 1)", True),
]


DIFFERENCES = [
    ("calendar-remainder", "toString(duration.between(date('2024-02-29'),date('2025-02-28')))",
                           "P11M30D"),
    ("whole-months", "duration.inMonths(date('2024-01-31'),date('2024-02-29')).months", 0),
    ("reverse-calendar", "toString(duration.between(localdatetime('2024-03-01T01:00'),"
                         "localdatetime('2024-01-31T23:59')))", "P-1MT-1H-1M"),
    ("whole-days", "duration.inDays(localdatetime('2024-01-31T23:59'),"
                   "localdatetime('2024-03-01T01:00')).days", 29),
    ("daylight-spring", "duration.inSeconds(datetime('2024-03-09T12:00[America/New_York]'),"
                        "datetime('2024-03-10T12:00[America/New_York]')).hours", 23),
    ("daylight-autumn", "duration.inSeconds(datetime('2024-10-27T00:00[Europe/Paris]'),"
                        "date('2024-10-28')).hours", 25),
    ("mixed-offset", "toString(duration.between(datetime('2024-03-01T02:00+01:00'),"
                     "datetime('2024-04-01T01:00-02:00')))", "P1MT2H"),
    ("negative-delta", "duration.inSeconds(localtime('00:00:00.000000001'),"
                       "localtime('00:00')).nanoseconds", -1),
    ("null-delta", "duration.between(null,null)", None),
]


DURATION = [
    ("elapsed-zero", "toString(duration({minutes:1,seconds:-60}))", "PT0S"),
    ("elapsed-negative", "toString(duration('PT-60.1S'))", "PT-1M-0.1S"),
    ("elapsed-nanos", "duration('PT-0.000000001S').nanosecondsOfSecond", 999999999),
    ("elapsed-floor", "duration('PT-0.000000001S').seconds", -1),
    ("elapsed-fields", "duration({years:1,months:5}).monthsOfQuarter", 2),
    ("elapsed-fraction", "toString(duration({months:0.75}))", "P22DT19H51M49.5S"),
    ("elapsed-calendar", "duration('P1D')=duration('PT24H')", False),
    ("elapsed-compare", "duration('P1D')<duration('P2D')", None),
    ("elapsed-null", "duration(null)", None),
]


CLOCKS = [
    ("clock-consistency", "datetime() = datetime.statement()", True),
    ("clock-seconds", "timestamp() = datetime.statement().epochMillis", True),
    ("clock-wall", "datetime.realtime().offsetSeconds", 0),
    ("clock-transaction", "datetime.transaction() = datetime.transaction()", True),
    ("clock-offset", "datetime.statement('+05:45').offsetSeconds", 20700),
    ("clock-zone", "datetime.statement('America/New_York').timezone", "America/New_York"),
    ("clock-map", "datetime({timezone:'Europe/Paris'}) = datetime.statement('Europe/Paris')", True),
    ("clock-local", "localtime.statement('+05:45') = localtime(datetime.statement('+05:45'))", True),
    ("clock-null", "[date.transaction(null), time.statement(null), localdatetime.realtime(null)]",
                   [None, None, None]),
    ("clock-elapsed", "duration.inSeconds(localtime(),localtime()).nanoseconds", 0),
]


TEMPORAL = [
    ("civil-date", "toString(date('2024-02-29'))", "2024-02-29"),
    ("ordinal-date", "date({year:2024,ordinalDay:60})=date('2024-02-29')", True),
    ("week-date", "date('2021-01-01').weekYear", 2020),
    ("local-nanos", "localtime('12:13:14.000000019').nanosecond", 19),
    ("fraction", "localtime({hour:0,minute:0,second:0,millisecond:7,"
                 "microsecond:8,nanosecond:9}).nanosecond", 7008009),
    ("offset-seconds", "time('12:00-05:30').offsetSeconds", -19800),
    ("summer-zone", "datetime('2024-07-01T12:00[Europe/Paris]').offsetSeconds", 7200),
    ("winter-zone", "datetime('2024-01-12T12:00[Europe/Paris]').offsetSeconds", 3600),
    ("zoned-fold", "datetime('2024-11-03T01:30-05:00[America/New_York]').epochSeconds - "
                   "datetime('2024-11-03T01:30-04:00[America/New_York]').epochSeconds", 3600),
    ("select-region", "datetime({date:date('2024-07-01'),"
                      "time:datetime('2024-01-12T12:00[Europe/Paris]'),timezone:'Z'}).hour", 10),
    ("epoch-floor", "datetime.fromEpoch(-1,999999999).epochMillis", -1),
    ("epoch-millis", "datetime.fromEpochMillis(-1).nanosecond", 999000000),
    ("trim-precision", "time.truncate('microsecond',time('12:13:14.987654321Z'),"
                       "{nanosecond:8}).nanosecond", 987654008),
    ("trim-region", "datetime.truncate('year',"
                    "datetime('2024-07-01T15:45[Europe/Paris]')).offsetSeconds", 3600),
    ("temporal-null", "date(null)", None),
]


def scalar_probes(entries=SCALARS):
    return [(name, "RETURN " + expr + " AS k", [[expected]]) for name, expr, expected in entries]


def cases(entries=SCALARS):
    return from_probes(scalar_probes(entries))


def list_probes():
    return scalar_probes(LISTS) + [
        ("list-order", "UNWIND [[10],[2,0],[2],[1]] AS x WITH x ORDER BY x "
                       "RETURN collect(x) AS k", [[[[1], [2], [2, 0], [10]]]]),
    ]


def from_probes(probes):
    return {name: [sql(query, ["k"], rows)] for name, query, rows in probes}
