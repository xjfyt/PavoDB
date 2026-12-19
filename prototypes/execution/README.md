# PavoDB 查询执行原型

> **维护提示** — 路径语义、执行预算、写事务接口及样例变化时更新
> **最后验证** — 2026-12-19

## 一、接口与复现

`src/lib.rs` 接收已绑定的查询。只读查询走 `read`，直接借用快照。写查询走 `execute`，只允许传入未提交的事务私有图。调用者负责提交或出错后丢弃更改。DDL 和内省调用由上层处理。

集成后在仓库根目录执行 `cargo test --locked -p pavodb-execution`。其中 `tests/query.rs` 使用合成数据直接调用解析器与执行器，未经过绑定器和磁盘存储。两点环的最小复现逐条执行如下语句。

```cypher
CREATE NODE TABLE V(id INT64, PRIMARY KEY(id));
CREATE REL TABLE E(FROM V TO V);
CREATE (:V {id:1}), (:V {id:2});
MATCH (a:V {id:1}), (b:V {id:2}) CREATE (a)-[:E]->(b), (b)-[:E]->(a);
MATCH (a:V {id:1})-[:E*1..3]->(b:V) RETURN b.id ORDER BY b.id;
```

期望为三行，依次是 1、2、2。边按身份保留，平行边分别计数，同一条自环有向展开一次，无向匹配保留两种方向。

## 二、语义与限制

- `src/traversal.rs` 优先复用已绑定节点。显式标签加主键属性或简单等式可触发主键查找，其他起点扫描节点。按书写顺序连接各模式。整个 `OPTIONAL MATCH` 包含其过滤器，无匹配时补齐空值。
- 有界变长路径逐层枚举。`WALK` 允许重复，`TRAIL` 在单段内禁止重复边，`ACYCLIC` 在单段内禁止重复节点，起点也计入。两点环的 `ACYCLIC` 因此只返回 2，与 Ladybug 0.21.2 先期样本存在差异。
- `SHORTEST` 按目标保留首次发现的路径，`ALL SHORTEST` 保留等长路径。先求最短距离再判断长度下限，起点距离为零。边标签与边属性在扩展前过滤，`WHERE` 在选路后过滤。仅最短路径可以省略上限。路径含 `_nodes` 和 `_rels`，变长关系变量为边数组。
- `src/writes.rs` 在同一事务中按完整模式执行 `MERGE`。创建关系要求指定方向与单跳。删除先合并重复身份、先删边再删节点。普通删除仍受邻边约束。
- `src/expr.rs` 负责表达式及投影。执行按子句物化行，遍历队列保留路径引用。扫描、行与路径展开使用共享工作预算和累计分配估算。估算不能替代进程内存上限。尚无磁盘溢写或代价优化。

## 三、更新实体属性

[更新执行](src/updates.rs) 接收绑定计划。先建节点表，再依次运行下列语句。两次合并分别创建和匹配同一节点，引用数从 1 变为 2，清空名称不删除节点。

```cypher
CREATE NODE TABLE Paper(id INT64, title STRING, cites INT64, PRIMARY KEY(id));
MERGE (p:Paper {id:1}) ON CREATE SET p.title='城市公园', p.cites=1 ON MATCH SET p.cites=p.cites+1 RETURN p.cites;
MERGE (p:Paper {id:1}) ON CREATE SET p.title='城市公园', p.cites=1 ON MATCH SET p.cites=p.cites+1 RETURN p.cites;
MATCH (p:Paper {id:1}) REMOVE p.title RETURN p.id, p.title;
```

- 支持节点和关系的已声明非主键字段。`REMOVE p.title` 与 `SET p.title=NULL` 都保留列结构。未匹配的可选目标为 NULL 时跳过该项。
- 按输入行顺序执行，每行按赋值书写顺序更新。前一项写入可被后一项读取。多行命中同一实体会逐行更新。子句结束后变量、直接别名与路径展示最终属性。先前投影出的标量、列表和映射保留投影时的值。
- `MERGE` 命中完整模式时，对每条匹配执行 `ON MATCH SET`。未命中时创建模式并执行 `ON CREATE SET`。事务失败须回滚。请用 [更新用例](tests/updates.rs) 复核读写分类、主键约束、重复行和路径。
