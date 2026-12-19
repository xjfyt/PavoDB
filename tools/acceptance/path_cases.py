"""固定图分别覆盖平行边、自环、环路、同长路径与带权证据。"""

from scenarios import flow, query as q, reject, rust
from write_cases import EDGE, LINK, LINKED, PAIR, V


LOOP = q("MATCH (a:V {id:1}) CREATE (a)-[:E {lane:1}]->(a)")
CYCLE = [*LINKED, q(PAIR + "CREATE (b)-[:E {lane:8}]->(a)")]
DIAMOND = [
    V, EDGE, q("CREATE (:V {id:1}), (:V {id:2}), (:V {id:3}), (:V {id:4})"),
    q("MATCH (a:V {id:1}), (b:V {id:2}), (c:V {id:3}), (d:V {id:4}) "
      "CREATE (a)-[:E {lane:1}]->(b), (a)-[:E {lane:2}]->(c), "
      "(b)-[:E {lane:3}]->(d), (c)-[:E {lane:4}]->(d)"),
]
START = "MATCH p=(a:V {id:1})-"
END = "->(b:V) RETURN b.id,length(p) ORDER BY b.id,length(p)"
COLS = ["b.id", "length(p)"]
DIRECT = q("MATCH (a:V {id:1}), (d:V {id:4}) CREATE (a)-[:E {lane:12}]->(d)")
WEIGHT = {"source": {"label": "V", "key": 1}, "target": {"label": "V", "key": 4},
          "edgeLabels": ["E"], "weight": "lane"}
PROOF = ["nodeId", "cost", "nodes", "edges"]


CASES = [
    flow("P01", "右端主键定位保留前驱与边身份", *DIAMOND,
         q("MATCH (a:V)-[e:E]->(b:V {id:4}) RETURN a.id,e.lane ORDER BY a.id",
           ["a.id", "e.lane"], [[2, 3], [3, 4]])),
    flow("P02", "逆向两跳的关系数组沿遍历顺序排列", *DIAMOND,
         q("MATCH p=(a:V {id:4})<-[r:E*2]-(b:V) RETURN b.id,r[0].lane,r[1].lane,nodes(p)[1].id",
           ["b.id", "r[0].lane", "r[1].lane", "nodes(p)[1].id"],
           [[1, 3, 1, 2], [1, 4, 2, 3]], ordered=False)),
    flow("P03", "无向自环保留两个方向且普通边双向可见", *LINKED, LOOP,
         q("MATCH (a:V)-[:E]-(b:V) RETURN a.id,b.id", ["a.id", "b.id"],
           [[1, 1], [1, 1], [1, 2], [2, 1]], ordered=False)),
    flow("P04", "重复端点变量只允许真正自环", *LINKED, LOOP,
         q("MATCH (a:V)-[r:E]->(a) RETURN a.id,r.lane", ["a.id", "r.lane"], [[1, 1]])),
    flow("P05", "同属性平行边以不同身份返回", *LINKED, LINK,
         q("MATCH (a:V)-[r:E]->(b:V) RETURN id(r) AS i,r.lane ORDER BY i", ["i", "r.lane"],
           [[3, 7], [4, 7]])),
    flow("P06", "定长链中间节点与两次扩展的属性同时匹配", *DIAMOND,
         q("MATCH (a:V)-[:E {lane:2}]->(m:V)-[:E]->(b:V {id:4}) RETURN a.id,m.id",
           ["a.id", "m.id"], [[1, 3]])),
    flow("P07", "零跳返回原节点、单节点路径与空边数组", *LINKED,
         q(START + "[r:E*0]->(b:V) RETURN b.id,length(p),size(nodes(p)),r",
           COLS + ["size(nodes(p))", "r"], [[1, 0, 1, []]])),
    flow("P08", "任意游走允许重复起点和已走过的边", *CYCLE,
         q(START + "[:E*WALK 1..3]" + END, COLS, [[1, 2], [2, 1], [2, 3]])),
    flow("P09", "不重复边的轨迹可以回到起点", *CYCLE,
         q(START + "[:E*TRAIL 1..3]" + END, COLS, [[1, 2], [2, 1]])),
    flow("P10", "无环遍历将起点计入已访问节点", *CYCLE,
         q(START + "[:E*ACYCLIC 1..3]" + END, COLS, [[2, 1]])),
    flow("P11", "无向轨迹不能折返复用同一物理边", *LINKED,
         q("MATCH (a:V {id:1})-[:E*TRAIL 2]-(a) RETURN a.id", ["a.id"], [])),
    flow("P12", "无向轨迹可借另一条平行边折返", *LINKED, LINK,
         q("MATCH (a:V {id:1})-[r:E*TRAIL 2]-(a) RETURN size(r) AS n", ["n"], [[2], [2]])),
    flow("P13", "命名路径中节点和关系数量与长度一致", *DIAMOND,
         q(START + "[:E*2]->(b:V) RETURN nodes(p)[1].id AS m,length(p) AS n,"
           "size(nodes(p)) AS vs,size(relationships(p)) AS es ORDER BY m",
           ["m", "n", "vs", "es"], [[2, 2, 3, 2], [3, 2, 3, 2]])),
    flow("P14", "无上界最短路径含零跳且每个终点只返回一次", *DIAMOND,
         q(START + "[:E*SHORTEST 0..]" + END, COLS, [[1, 0], [2, 1], [3, 1], [4, 2]])),
    flow("P15", "同长最短路径保留两个不同中继", *DIAMOND,
         q(START + "[:E*ALL SHORTEST 1..3]->(b:V {id:4}) RETURN nodes(p)[1].id AS m ORDER BY m",
           ["m"], [[2], [3]])),
    flow("P16", "最短距离先于长度下限判定", *DIAMOND, DIRECT,
         q(START + "[:E*SHORTEST 2..3]" + END, COLS, [])),
    flow("P17", "起点的最短距离为零且不会被环路替代", *CYCLE,
         q(START + "[:E*ALL SHORTEST 1..4]" + END, COLS, [[2, 1]])),
    flow("P18", "变长模式的边属性在每次扩展前过滤", *DIAMOND,
         q(START + "[:E*1..2 {lane:1}]" + END, COLS, [[2, 1]])),
    flow("P19", "路径过滤剔除已选最短路后不补较长路线", *DIAMOND, DIRECT,
         q(START + "[:E*SHORTEST 1..3]->(b:V {id:4}) WHERE length(p)>1 RETURN b.id",
           ["b.id"], [])),
    flow("P20", "可选终端无出边时路径和终点同时补空", *DIAMOND,
         q("MATCH (a:V {id:4}) OPTIONAL MATCH p=(a)-[:E*1..2]->(b:V) RETURN p,b.id",
           ["p", "b.id"], [[None, None]])),
    flow("P21", "跨标签扩展满足关系表中声明的多组端点", V,
         q("CREATE NODE TABLE W(code STRING PRIMARY KEY)"),
         q("CREATE REL TABLE F(FROM V TO V, FROM V TO W)"),
         q("CREATE (a:V {id:1}),(b:V {id:2}),(w:W {code:'ok'}),(a)-[:F]->(b),(b)-[:F]->(w)"),
         q(START + "[:F*1..2]->(w:W) RETURN w.code,length(p)", ["w.code", "length(p)"], [["ok", 2]])),
    flow("P22", "反向区间在解析时拒绝", *LINKED,
         reject("MATCH (a:V)-[:E*3..2]->(b:V) RETURN b.id", "parse", "reversed path interval")),
    flow("P23", "非最短遍历要求显式上界", *CYCLE,
         reject("MATCH (a:V)-[:E*1..]->(b:V) RETURN b.id", "unsupported", "upper bound")),
    flow("P24", "非法边字段不能被空结果吞掉", V, EDGE,
         reject("MATCH (a:V)-[:E*1..2 {ghost:1}]->(b:V) RETURN b.id", "bind", "unknown property")),
    flow("P25", "加权最短路径选择成本更低的两跳并列出证据", *DIAMOND, DIRECT,
         q("CALL algo.dijkstra($o) RETURN *", PROOF, [[4, 4.0, [1, 2, 4], [5, 7]]], params={"o": WEIGHT})),
    flow("P26", "多条低成本路径按权重排序并按上限截断", *DIAMOND, DIRECT,
         q("CALL algo.k_shortest($o) RETURN *", PROOF,
           [[4, 4.0, [1, 2, 4], [5, 7]], [4, 6.0, [1, 3, 4], [6, 8]]], params={"o": {**WEIGHT, "k": 2}})),
    flow("P27", "负权边不能静默降级成默认权重", *DIAMOND,
         q("MATCH (a:V {id:1}), (d:V {id:4}) CREATE (a)-[:E {lane:-1}]->(d)"),
         reject("CALL algo.dijkstra($o) RETURN *", "bind", "nonnegative", params={"o": WEIGHT})),
    rust("P28", "磁盘单跳按锚点保持方向、顺序与平行边", "pavodb", "disk_query",
         "anchored_neighbors_preserve_direction_order_and_parallel_edges"),
    rust("P29", "磁盘邻接拒绝不明确的锚点和无锚点扩展", "pavodb", "disk_query",
         "ambiguous_or_unanchored_expansions_are_refused"),
    rust("P30", "属性索引候选复核剩余条件并保留平行边", "pavodb", "disk_plans",
         "selective_candidates_keep_full_semantics_and_parallel_edges"),
]
