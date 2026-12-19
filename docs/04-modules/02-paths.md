# 遍历、最短路径与生成森林

> **对应代码** — [路径算法](../../crates/pavodb-analytics/src/paths.rs) 负责只读遍历与路径证据，[回归用例](../../crates/pavodb-analytics/src/paths/tests.rs) 覆盖平行边、环、孤点与预算
> **维护提示** — 投影、算法名称、参数或返回列变化时同步维护
> **最后验证** — 2026-12-19（代码复核，运行结果见集中验收）

## 一、传入实体身份

在同一读事务内先用业务键查出 `id(n)`，再把返回的内部节点 ID 作为 `source` 与 `target`。这些 ID 仅适用于当前数据库。重新导入后需按业务键重新定位。下面两句分别执行，第一句中的 `$from` 和 `$to` 是业务键。

```cypher
MATCH (a:V {key:$from}), (b:V {key:$to}) RETURN id(a), id(b)
CALL algo.k_shortest($options) RETURN *
```

若上一步返回 1 与 4，第二句可传入以下参数对象。仅计算 `E` 类型关系，以 `cost` 属性为代价，保留最多三条四跳以内的路径。

```json
{"options":{"source":1,"target":4,"edgeLabels":["E"],"weight":"cost","k":3,"maxDepth":4}}
```

投影可用 `nodeLabels`、`edgeLabels` 限制范围。默认沿有向边，`directed:false` 允许反向遍历。无权时每条边代价为 1。只接受有限非负权值。遍历、可达性与拓扑排序忽略权值，按跳数或方向处理。

## 二、操作与输出

| 过程 | 参数 | 返回列与行为 |
|---|---|---|
| `algo.bfs` | 必填 `source`，可选 `maxDepth`、`limit` | `nodeId, depth, parentId, edgeId`，按最少跳数分层访问 |
| `algo.dfs` | 同上 | 同上，沿首次发现的分支深入并回溯 |
| `algo.reachable` | 必填 `source, target`，可选 `maxDepth` | `reachable, hops`，不可达返回一行 `false, null` |
| `algo.dijkstra` | 必填 `source`，可选 `target` 或 `limit`，二者互斥 | `nodeId, cost, nodes, edges`，到单个目标或到所有可达节点的一条最短路径 |
| `algo.k_shortest` | 必填 `source, target`，可选 `k` 和 `maxDepth` | 同上，返回代价最低的前 k 条简单路径，平行边分别计数 |
| `algo.topological` | 要求有向投影 | `nodeId, position`，位置从 0 开始，同一时刻优先选取 ID 最小的零入度节点 |
| `algo.mst` | 必填 `directed:false` | `componentRoot, nodeId, parentId, edgeId, weight`，每个连通分量一棵最小生成树，按边权再按边 ID 选择 |

- `maxDepth` 为非负整数，默认最多为投影节点数减一，0 只允许起点。`limit` 为 1 到 100000，默认 100000，计入起点。`k` 为 1 到 100，默认 3。DFS 的深度指首次发现时的树深，需找齐给定跳数内的节点时用 BFS。
- 遍历的起点以及生成森林中每个分量的根节点均无父节点和父边。森林以各分量最小 ID 为根，根权重为 0，孤点也有一行。拓扑遇环时整次调用失败，错误包含一个位于环上的节点 ID。
- `nodes` 和 `edges` 是从起点到终点的节点与关系 ID 数组。路径代价按浮点数累加，按代价、跳数、入队次序依次比较。源点到自身只有零跳简单路径。目标不可达或无满足深度要求的路径时返回零行。证据中的边可用 `MATCH ()-[e]->() WHERE id(e) IN $ids RETURN e` 取回属性，按原数组顺序重新关联。

## 三、预算与边界

BFS、DFS 和路径回溯采用迭代实现。Dijkstra 在同一节点只保留最优代价和跳数，单源输出每个终点的完整证据，长链上结果总量可能随节点数呈平方增长。只需一条路径时应传 `target`。

前 k 条路径按代价扩展前缀，使用反向跳数下界剪枝，路径内禁止重复节点。即使 k 较小，稠密图或零权边较多时也可能枚举大量前缀。建议先限定节点、边类型和最大深度。预算耗尽、调用取消、代价溢出或参数非法均返回错误，不返回部分路径。完整工作区的回归入口为 `cargo test --locked -p pavodb-analytics paths::tests`。
