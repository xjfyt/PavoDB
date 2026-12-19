"""写入成功、约束冲突和失败后的二次查询。"""

from catalog_cases import EMPTY, N, S, V
from scenarios import flow, query as q, reject, rust, step


ONE = q("CREATE (:V {id:1,name:'x',score:3})")
TWO = q("CREATE (:V {id:1}), (:V {id:2})")
EDGE = q("CREATE REL TABLE E(FROM V TO V, lane INT64)")
PAIR = "MATCH (a:V {id:1}), (b:V {id:2}) "
LINK = q(PAIR + "CREATE (a)-[:E {lane:7}]->(b)")
LINKED = [V, EDGE, TWO, LINK]
REL = "MATCH (a:V)-[r:E]->(b:V) "
MERGE = ("MERGE (n:V {id:1}) ON CREATE SET n.name='new',n.score=1 "
         "ON MATCH SET n.score=n.score+2 RETURN n.name,n.score")
MERGE_EDGE = (PAIR + "MERGE (a)-[r:E]->(b) ON CREATE SET r.lane=7 "
              "ON MATCH SET r.lane=r.lane+1 RETURN r.lane")
N1 = q("CREATE (:N {id:1,a:'x',b:1})")
N2 = q("CREATE (:N {id:2,a:'y',b:1})")
READ_N = "MATCH (n:N) RETURN n.id,n.a,n.b ORDER BY n.id"
COLS_N = ["n.id", "n.a", "n.b"]


def ids(*keys):
    return q("MATCH (n:V) RETURN n.id ORDER BY n.id", ["n.id"], [[key] for key in keys])


def edges(*rows):
    return q(REL + "RETURN a.id,b.id,r.lane", ["a.id", "b.id", "r.lane"], rows, ordered=False)


CASES = [
    flow("W01", "批次末行主键重复撤销整句", V, ONE,
         reject("UNWIND [2,3,1] AS x CREATE (:V {id:x})", "constraint"), ids(1)),
    flow("W02", "省略主键不能隐式分配业务编号", V,
         reject("CREATE (:V {name:'missing'})", "constraint", "NULL primary key"), ids()),
    flow("W03", "主键更新和删除均不破坏原定位", V, ONE,
         reject("MATCH (n:V) SET n.id=2", "constraint", "immutable"),
         reject("MATCH (n:V) REMOVE n.id", "constraint", "immutable"),
         q("MATCH (n:V {id:1}) RETURN n.name", ["n.name"], [["x"]])),
    flow("W04", "非声明端点连边失败不污染已有邻接", *LINKED, S,
         q("CREATE (:S {code:'z'})"),
         reject("MATCH (a:V), (b:S) CREATE (a)-[:E]->(b)", "constraint", "invalid endpoints"),
         edges([1, 2, 7])),
    flow("W05", "合并节点按创建与命中走不同分支", V,
         q(MERGE, ["n.name", "n.score"], [["new", 1]]),
         q(MERGE, ["n.name", "n.score"], [["new", 3]]), ids(1)),
    flow("W06", "合并关系按完整端点更新且不复制", V, EDGE, TWO,
         q(MERGE_EDGE, ["r.lane"], [[7]]), q(MERGE_EDGE, ["r.lane"], [[8]]), edges([1, 2, 8])),
    flow("W07", "匹配平行边的合并分支逐边更新", *LINKED, LINK,
         q(MERGE_EDGE, ["r.lane"], [[8], [8]]), edges([1, 2, 8], [1, 2, 8])),
    flow("W08", "逐行映射参数写入不同字段且保留未给定值", V, ONE,
         q("UNWIND $rows AS x MERGE (n:V {id:x.k}) SET n += x.p RETURN n.id,n.name,n.score ORDER BY n.id",
           ["n.id", "n.name", "n.score"], [[1, "x", 8], [2, "new", None]],
           params={"rows": [{"k": 1, "p": {"score": 8}}, {"k": 2, "p": {"name": "new"}}]})),
    flow("W09", "同个映射内的交换读取更新前的行",
         q("CREATE NODE TABLE A(id INT64 PRIMARY KEY, x INT64, y INT64)"),
         q("CREATE (:A {id:1,x:10,y:20})"),
         q("MATCH (n:A) SET n += {x:n.y,y:n.x} RETURN n.x,n.y", ["n.x", "n.y"], [[20, 10]])),
    flow("W10", "顺序赋值刷新实体别名但不改变历史标量", V, ONE,
         q("MATCH (n:V) WITH n,n AS m,n.score AS before SET n.score=n.score+1,m.score=m.score*2 "
           "RETURN n.score,m.score,before", ["n.score", "m.score", "before"], [[8, 8, 3]])),
    flow("W11", "动态补丁最后一行失败会撤销前行更改和新实体", V, ONE,
         reject("UNWIND $rows AS x MERGE (n:V {id:x.k}) SET n += x.p", "bind", "property extra",
                params={"rows": [{"k": 1, "p": {"name": "bad"}}, {"k": 2, "p": {"extra": 3}}]}),
         q("MATCH (n:V) RETURN n.id,n.name", ["n.id", "n.name"], [[1, "x"]])),
    flow("W12", "清除关系属性保留边和两端节点", *LINKED,
         q(REL + "REMOVE r.lane"), edges([1, 2, None]), ids(1, 2)),
    flow("W13", "可选空目标跳过更新且不产生新实体", V,
         q("OPTIONAL MATCH (n:V {id:1}) SET n += {name:'ignored'} RETURN n", ["n"], [[None]]), ids()),
    flow("W14", "普通节点删除受邻边约束并保留邻接", *LINKED,
         reject("MATCH (v:V {id:1}) DELETE v", "constraint"), edges([1, 2, 7]), ids(1, 2)),
    flow("W15", "级联删除同时清理自环、入边和平行出边", *LINKED, LINK,
         q(PAIR + "CREATE (a)-[:E]->(a), (b)-[:E]->(a), (b)-[:E {lane:9}]->(b)"),
         q("MATCH (v:V {id:1}) DETACH DELETE v"), ids(2), edges([2, 2, 9])),
    flow("W16", "同一删除子句先删边并合并重复节点身份", *LINKED, LINK,
         q(REL + "DELETE a,r"), ids(2), edges()),
    flow("W17", "删除后复用业务主键不会继承旧邻接或物理身份", *LINKED,
         q("MATCH (v:V {id:1}) DETACH DELETE v"), q("CREATE (:V {id:1})"), edges(),
         q("MATCH (v:V {id:1}) RETURN id(v)", ["id(v)"], [[4]])),
    flow("W18", "批量连边仅跳过缺失端点并保留重复输入", V, EDGE, TWO,
         q("UNWIND [[1,2],[9,1],[1,2],[2,2]] AS x MATCH (a:V {id:x[0]}), (b:V {id:x[1]}) "
           "CREATE (a)-[:E {lane:1}]->(b)"), edges([1, 2, 1], [1, 2, 1], [2, 2, 1])),
    flow("W19", "非空字段缺失或被清除均不能发布", N, N1,
         reject("CREATE (:N {id:2})", "constraint"), reject("MATCH (n:N) REMOVE n.a", "constraint"),
         q(READ_N, COLS_N, [[1, "x", 1]])),
    flow("W20", "复合唯一键中空元组可并存而非空元组冲突", N, N1,
         q("CREATE (:N {id:2,a:'x'}), (:N {id:3,a:'x'})"),
         reject("CREATE (:N {id:4,a:'x',b:1})", "constraint", "duplicate UNIQUE"),
         q(READ_N, COLS_N, [[1, "x", 1], [2, "x", None], [3, "x", None]])),
    flow("W21", "同一事务可在提交前交换唯一键", N, N1, N2,
         step("begin", tx=True), q("MATCH (n:N {id:1}) SET n.a='y'", tx=True),
         q("MATCH (n:N {id:2}) SET n.a='x'", tx=True), step("commit"),
         q(READ_N, COLS_N, [[1, "y", 1], [2, "x", 1]])),
    flow("W22", "提交时的唯一冲突会撤销事务内无关插入", N, N1,
         step("begin", tx=True), q("CREATE (:N {id:2,a:'y'}), (:N {id:3,a:'x',b:1})", tx=True),
         step("commit", fail="constraint", reason="duplicate UNIQUE"), step("close"),
         step("open", path="@db", existing=True), q(READ_N, COLS_N, [[1, "x", 1]]), path="@db"),
    flow("W23", "关系唯一键跨端点生效", V, TWO,
         q("CREATE REL TABLE E(FROM V TO V, lane INT64 NOT NULL, UNIQUE(lane))"), LINK,
         reject(PAIR + "CREATE (b)-[:E {lane:7}]->(a)", "constraint", "duplicate UNIQUE"),
         edges([1, 2, 7])),
    flow("W24", "唯一键中列名重复不创建半张表",
         reject("CREATE NODE TABLE A(id INT64 PRIMARY KEY, x STRING, UNIQUE(x,x))",
                "bind", "duplicate UNIQUE"), EMPTY),
    flow("W25", "浮点唯一键不能默认为文本比较",
         reject("CREATE NODE TABLE A(id INT64 PRIMARY KEY, x DOUBLE, UNIQUE(x))",
                "unsupported", "DOUBLE"), EMPTY),
    flow("W26", "复合键含分隔符仍按字段区分",
         q("CREATE NODE TABLE A(id INT64 PRIMARY KEY, x STRING, y STRING, UNIQUE(x,y))"),
         q("CREATE (:A {id:1,x:'a|b',y:'c'}), (:A {id:2,x:'a',y:'b|c'})"),
         q("MATCH (n:A) RETURN n.x,n.y ORDER BY n.id", ["n.x", "n.y"], [["a|b", "c"], ["a", "b|c"]])),
    rust("W27", "批量写入解析跨表异型主键并按输入顺序返回标识", "pavodb", "bulk",
         "mixed_tables_use_typed_keys_and_return_ids_in_input_order"),
    rust("W28", "批量流解码错误中止读取并释放写者", "pavodb", "bulk",
         "decoder_error_stops_the_stream_and_releases_the_writer"),
    rust("W29", "工作量、物化预算及末次取消均撤销批量写入", "pavodb", "bulk",
         "work_and_materialization_limits_and_late_cancel_discard_writes"),
    rust("W30", "单写者可在提交前混合查询和批量写入", "pavodb", "bulk",
         "single_writer_reads_cypher_and_bulk_writes_until_commit"),
]
