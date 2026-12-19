"""M1 inputs and independent assertions. A scenario starts with a fresh file."""
from dataclasses import dataclass

NAMES = (
    "单节点表", "复合端点关系表", "重复主键", "非法端点", "内省列序",
    "参数化插入", "缺参数", "Unicode 与引号", "64 位整数", "NULL 与缺失值",
    "有向与反向查询", "无向与自环", "平行边", "零跳", "环路路径重数",
    "OPTIONAL 空行", "WITH 作用域", "空聚合", "DISTINCT 与排序", "MERGE 已绑定变量",
    "显式回滚", "成功提交再开", "写冲突", "长读快照", "关闭释放文件锁",
    "普通删除拒绝", "级联删除自环", "提交前取消", "提交后进程退出", "未知版本拒绝写",
    "类型和空值往返", "多端点对拆分", "平行边回导", "损坏分片", "失败后原件不变",
    "浏览内省", "邻居展开", "标量表格", "只读拒绝写", "UI 关闭后接口边界",
)
REGISTRY = {f"C{n:02}": name for n, name in enumerate(NAMES, 1)}
CORE = {"C01", "C03", "C06", "C11", "C13", "C15", "C21", "C22", "C30", "C32"}


@dataclass
class Step:
    request: dict
    columns: tuple = ()
    rows: tuple = ()
    ordered: bool = False
    errors: tuple = ()


def sql(query, columns=(), rows=(), *, params=None, ordered=False, errors=()):
    request = dict(op="execute", query=query)
    if params:
        request["params"] = params
    return Step(request, tuple(columns), tuple(rows), ordered, errors)


def op(name):
    return Step(dict(op=name))


V = sql("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))")
W = sql("CREATE NODE TABLE W(id INT64, PRIMARY KEY(id))")
T = sql("CREATE NODE TABLE V(id INT64, note STRING, PRIMARY KEY(id))")
E = sql("CREATE REL TABLE E(FROM V TO V)")
ONE = sql("CREATE (:V {id: 1})")
TWO = sql("CREATE (:V {id: 1}), (:V {id: 2})")
PAIR = "MATCH (a:V),(b:V) WHERE a.id = 1 AND b.id = 2 "
EDGE = sql(PAIR + "CREATE (a)-[:E]->(b)")
LOOP = sql("MATCH (a:V {id:1}) CREATE (a)-[:E]->(a)")
READ = sql("MATCH (a:V)-[:E]->(b:V) RETURN a.id AS x, b.id AS y", ["x", "y"], [[1, 2]])
BODY = [V, E, TWO]
NOTE = "甲 'β' 李"
MAX_I64 = (1 << 63) - 1


def ids(*values):
    return sql("MATCH (v:V) RETURN v.id AS k", ["k"], [[v] for v in values])


def count(value):
    return sql("MATCH (v:V) RETURN count(*) AS n", ["n"], [[value]])


SCENARIOS = {
    "C01": [V, count(0)],
    "C02": [V, W, sql("CREATE REL TABLE E(FROM V TO V, FROM V TO W)"), ONE,
            sql("CREATE (:W {id: 2})"), LOOP,
            sql("MATCH (a:V), (b:W) CREATE (a)-[:E]->(b)"),
            sql("MATCH (a:V)-[:E]->(b:V) RETURN b.id AS x", ["x"], [[1]]),
            sql("MATCH (a:V)-[:E]->(b:W) RETURN b.id AS x", ["x"], [[2]])],
    "C03": [V, ONE, sql("CREATE (:V {id: 1})", errors=("constraint",)), ids(1)],
    "C04": [V, W, E, ONE, sql("CREATE (:W {id: 2})"),
            sql("MATCH (a:V), (b:W) CREATE (a)-[:E]->(b)", errors=("constraint", "bind")),
            sql("MATCH (a:V)-[:E]->(b:V) RETURN count(*) AS n", ["n"], [[0]])],
    "C05": [T, sql("CALL table_info('V') RETURN *",
                   ["property id", "name", "type", "default expression", "primary key"],
                   [[0, "id", "INT64", "NULL", True], [1, "note", "STRING", "NULL", False]])],
    "C06": [V, sql("CREATE (:V {id:$x})", params={"x": 42}), ids(42)],
    "C07": [V, sql("CREATE (:V {id:$missing})", errors=("bind",)), count(0)],
    "C08": [T, sql("CREATE (:V {id:1, note:\"甲 'β' 李\"})"),
            sql("MATCH (v:V) RETURN v.note AS s", ["s"], [[NOTE]])],
    "C09": [V, sql(f"CREATE (:V {{id:{MAX_I64}}})"), ids(MAX_I64)],
    "C10": [T, ONE, sql("CREATE (:V {id:2, note:NULL})"),
            sql("MATCH (v:V) RETURN v.note AS s", ["s"], [[None], [None]])],
    "C11": BODY + [EDGE, READ,
                   sql("MATCH (a:V)<-[:E]-(b:V) RETURN a.id AS x, b.id AS y",
                       ["x", "y"], [[2, 1]])],
    "C12": BODY + [EDGE, LOOP,
                   sql("MATCH (a:V)-[:E]-(b:V) RETURN a.id AS x, b.id AS y",
                       ["x", "y"], [[1, 2], [2, 1], [1, 1], [1, 1]])],
    "C13": BODY + [EDGE, EDGE,
                   sql("MATCH (a:V)-[:E]->(b:V) RETURN b.id AS k", ["k"], [[2], [2]])],
    "C14": BODY + [EDGE, sql("MATCH (a:V {id:1})-[:E*0..1]->(b:V) RETURN b.id AS k",
                            ["k"], [[1], [2]])],
    "C15": BODY + [sql(PAIR + "CREATE (a)-[:E]->(b), (b)-[:E]->(a)"),
                   sql("MATCH (a:V {id:1})-[:E*1..3]->(b:V) RETURN b.id ORDER BY b.id",
                       ["b.id"], [[1], [2], [2]], ordered=True)],
    "C16": [V, E, ONE, sql("MATCH (a:V) OPTIONAL MATCH (a)-[:E]->(b:V) RETURN b.id AS k",
                          ["k"], [[None]])],
    "C17": [V, ONE, sql("MATCH (a:V) WITH a.id AS x RETURN x", ["x"], [[1]]),
            sql("MATCH (a:V) WITH a.id AS x RETURN a.id", errors=("bind",))],
    "C18": [V, count(0)],
    "C19": BODY + [EDGE, EDGE, LOOP,
                   sql("MATCH (a:V)-[:E]->(b:V) RETURN DISTINCT b.id AS k ORDER BY k DESC",
                       ["k"], [[2], [1]], ordered=True)],
    "C20": BODY + [EDGE, sql(PAIR + "MERGE (a)-[:E]->(b)"), READ],
    "C21": [V, op("begin"), ONE, ids(1), op("rollback"), count(0)],
    "C22": [V, op("begin"), ONE, op("commit"), op("close"), op("open"), ids(1)],
    "C25": [V, ONE, op("close"), op("open"), ids(1)],
    "C26": BODY + [EDGE, sql("MATCH (a:V {id:1}) DELETE a", errors=("constraint",)), READ],
    "C27": [V, E, ONE, LOOP, sql("MATCH (a:V) DETACH DELETE a"), count(0),
            sql("MATCH (a:V)-[:E]->(b:V) RETURN count(*) AS n", ["n"], [[0]])],
}

# Separate contract for the opt-in execution policy. Require exactly the
# constraint stage reported by both engines. Keep the strict fixture unchanged.
NULL_PARAMETERS = dict(SCENARIOS, C07=[
    V, sql("CREATE (:V {id:$missing})", errors=("constraint",)), count(0),
    sql("CREATE NODE TABLE Opt(id INT64, note STRING, PRIMARY KEY(id))"),
    sql("CREATE (:Opt {id:1, note:$absent})"),
    sql("MATCH (n:Opt) RETURN n.note AS note", ["note"], [[None]]),
    sql("RETURN $absent IS NULL AS absent", ["absent"], [[None]]),
    sql("RETURN $absent IS NULL AS absent", ["absent"], [[True]], params={"absent": None}),
    sql("RETURN coalesce($absent, 'yes') AS value", ["value"], [[None]]),
    sql("RETURN coalesce($absent, 'yes') AS value", ["value"], [["yes"]], params={"absent": None}),
])
