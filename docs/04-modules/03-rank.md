# 节点排序与中心性

> **对应代码** — [八种只读过程](../../crates/pavodb-analytics/src/rank.rs) 与 [回归用例](../../crates/pavodb-analytics/src/rank/tests.rs)
> **维护提示** — 变更投影、归一化、迭代终止条件或返回列时同步核对
> **最后验证** — 2026-12-19

## 一、从主题节点寻找关联资料

例如在[文章与主题图](../../examples/knowledge.cypher)中，从“树冠覆盖”出发给相关文章排序。先取得本次快照的内部 ID。分数和物理 ID 均不写回数据库。

```cypher
MATCH (t:Topic {name:'树冠覆盖'}) RETURN id(t) AS seed
```

将查询到的 ID 放入 `seeds`。下面的两行 JSONL 用于已打开示例库的运行器，假设本次返回的 ID 为 5。文章指向主题，因此这里选用无向投影，让权重可以从主题传回文章。

```jsonl
{"id":10,"op":"execute","query":"CALL algo.pagerank($options) RETURN *","params":{"options":{"edgeLabels":["Mentions"],"directed":false,"seeds":[5],"topK":4}}}
{"id":11,"op":"execute","query":"CALL algo.degree() RETURN *"}
```

所有过程按 `score` 降序、同分按 `nodeId` 升序返回。首两列为这两个值，列序固定为 `nodeId, score`。可选正整数 `topK` 限制返回行数，默认返回投影内全部节点。它不减少排序前的图计算。可用 `nodeLabels` 和 `edgeLabels` 限定节点与边类型。默认 `directed=true`，平行边逐条参与运算。空图返回有列名的零行结果。

## 二、连接数量与迭代排名

这些过程接受 `weight` 指定有限非负边权属性，默认每条边权为 1。迭代过程在 `score` 后返回 `iterations` 和 `converged`。默认 `maxIterations=100`，范围 1 至 10000，默认 `tolerance=1e-8`，必须为有限正数。相邻两次向量的 L1 差不大于阈值时停止。达到轮数上限仍未收敛时，保留末轮结果并标注 `converged=false`。

| 过程 | 解释与参数 |
|---|---|
| `algo.degree` | 一次扫描。分数为入强度加出强度，额外返回 `inDegree, outDegree, inStrength, outStrength`。无向图两侧列相同，分数只取一侧强度。自环贡献两个端点。 |
| `algo.pagerank` | 默认阻尼 `damping=0.85`，范围为 0 至小于 1。按出权占比传播，零总出权的质量按重启分布回流。默认全图均匀重启，或传非空、互异、投影内的节点 ID 数组 `seeds` 在种子间均匀重启。 |
| `algo.hits` | `score` 为权威度，最后一列 `hub` 为枢纽度。两者各自 L2 归一化，收敛判据使用两向量的 L1 差之和。 |
| `algo.eigenvector` | 沿入边累积重要性，先按最大边权缩放，再加单位矩阵偏移以抑制二分图振荡，每轮 L2 归一化。当最大特征值不唯一时，结果依赖初始化，本实现使用均匀初值。 |
| `algo.katz` | 每轮取 `beta + alpha × 加权入邻居分数和`，保留原始尺度。默认 `beta=1`，需为有限正数。令 S 为最大出强度，默认 `alpha=0.9/max(S,1)`，要求有限非负且 `alpha × S < 1`，以保证收敛。 |

无权重贡献时，HITS 和特征向量中心性返回全零分数。迭代计算沿投影中每条邻接记录传播一次，无向自环在此只传播一次。

## 三、无权最短路中心性

这三项只按跳数计算，指定 `weight` 会报错。默认 `normalized=true`。设 n 为节点数，k 为从当前节点可达的其他节点数，d 为到达各节点的最短跳数。不可达点贡献零，孤点得分为零。

| 过程 | 计算规则 |
|---|---|
| `algo.closeness` | 可达集内的紧密度为 k 除以距离总和，默认再乘 k/(n−1) 修正连通性。 |
| `algo.harmonic` | 调和中心性为所有可达点的 1/d 之和，默认再除以 n−1。 |
| `algo.betweenness` | Brandes 逐源累积经过节点的最短路份额，排除路径两端，平行边形成不同路径。默认按有序端点对数 (n−1)(n−2) 归一化。关闭归一化时无向端点对只计一次。 |

紧密度和调和中心性默认计算从该点出发的距离，设 `incoming=true` 改为抵达该点的距离。中介中心性不接受该选项。

## 四、运行边界

对 n 个点、m 条投影邻接记录，迭代每轮用时量级 O(n+m)，最短路中心性全图用时量级 O(n(n+m))。各算法均复用 O(n) 工作空间，另计投影、结果和排序。推荐先通过标签缩小投影。浮点最短路计数在极多并行路径时可能损失精度。参数错误、运算溢出、预算不足及取消分别报告 `bind`、`execute`、`budget`、`cancelled`，不将中途结果包装成成功响应。

可用 `cargo test --locked -p pavodb-analytics rank::` 复核种子重启、孤点、平行边、归一化、迭代上限和取消。
