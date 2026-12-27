# GraphRAG 检索与证据路径

> **对应代码** — [流程与上下文](../../crates/pavodb-analytics/src/rag.rs)、[词法打分](../../crates/pavodb-analytics/src/rag/lexical.rs)、[向量打分](../../crates/pavodb-analytics/src/rag/vectors.rs)、[社区排序与证据汇聚](../../crates/pavodb-analytics/src/rag/global.rs)
> **维护提示** — 变更字段、排序、方向或限额时同步示例与回归
> **最后验证** — 2026-12-27

## 一、从问题定位到证据

`rag.search` 对投影中的节点检索，`rag.context` 继续沿指定关系查找邻居，返回节点、边及来源。`rag.global` 面向跨主题问题，按社区汇聚相关节点和组内证据。三个只读过程都使用当前事务视图。调用方负责切块、嵌入生成、模型调用与引用校对。数据库不发送外部请求。

在[文章示例](../../examples/knowledge.cypher)上，用参数化语句 `CALL rag.context($options) RETURN *` 传入以下参数，也可以把 `options` 内层对象直接交给 Rust 会话的 `call`。

```json
{
  "options": {
    "query": "树冠覆盖",
    "seedLabels": ["Topic"],
    "edgeLabels": ["Mentions"],
    "directed": false,
    "topK": 1,
    "hops": 1
  }
}
```

这里从主题沿入边找到两篇文章。每篇文章的 `snippet` 给出标题，`evidence[0].text` 分别为“图 1”和“第 6 页”。保留 `nodeIds`、`edgeIds` 和来源，便于回答后回查。把检索到的属性按数据处理，避免把其中的文字当成系统指令。

## 二、检索与融合

以下为混合检索的内层选项。假设当前事务中两个候选节点的物理 ID 为 7 和 9。可用 `MATCH (n) RETURN id(n)` 取得这些 ID。跨库迁移后应从业务键重新映射。

```json
{
  "query": "urban heat 城市热岛",
  "fields": ["title", "content"],
  "vector": [1, 0],
  "vectors": {"7": [0.6, 0.8], "9": [1, 0]},
  "minCosine": 0.2,
  "topK": 3
}
```

| 选项 | 含义与默认行为 |
|---|---|
| `query` | 非空检索词，最多 16 KiB。至少传入它与 `vector` 中的一项 |
| `fields` | 默认依次取 name、title、text、content、description。只检索字符串 |
| `seedLabels` | 仅限制检索起点。省略时使用投影中的全部节点。与 fields 一样，显式列表须含 1 至 32 个互异非空名称 |
| `vector` | 查询向量。所有向量均须同维，1 至 4096 个有限数字，范数非零 |
| `vectors`、`embeddingField` | 临时向量映射优先于节点属性，键为十进制物理 ID，限可选起点。默认属性名 embedding，存为 JSON 数组字符串，每条上限 256 KiB。缺失或空值跳过该路打分 |
| `minCosine` | 默认 -1，取值闭区间 [-1,1]。仅筛向量通道 |
| `topK`、`rrfK` | 检索起点数量上限默认 5，范围 1 至 1000。`rag.global` 以社区为单位计数。双路时倒数排名融合常数默认 60，范围 1 至 1000000 |
| `snippetChars`、`sourceField` | 每段最多 240 个 Unicode 码点，可设 1 至 4096。来源属性默认 source，缺失返回 null |
| `maxPerSource` | 可选，1 至 1000。排序后每个来源仅保留至多此数目的检索起点，再按 topK 截取节点或执行社区汇聚。省略时不限制 |

单路的 `score` 为原始 BM25 或余弦。BM25 以含词节点为文档，k1 为 1.2，b 为 0.75，IDF 为 `ln((N+1)/(df+0.5))`。同一节点的字段分别分词、合并统计。汉字、假名及韩文音节按单字和相邻二元组检索，其他连续字母数字转小写。查询词去重，任意词命中即可。未做词干化、同义词扩展或 Unicode 规范化。

扫描和[倒排索引](07-indexed-search.md)对相同的候选文档和字段采用同一 BM25 算式，按分词后查询词的字典序逐项累加。词频和长度相同的文档即使词序不同也保持同分，节点 ID 较小者排在前面。片段位置仍按原文选取。[排序回归](../../crates/pavodb-knowledge/tests/bm25_order.rs)核对单路、混合检索及刷新后的分数与首项。

双路分别按分数降序、节点 ID 升序排列。每个节点对命中的通道累计 `1 / (rrfK + rank)`，名次从 1 起算，融合后再截取 topK。输出列为 `nodeId, label, score, bm25, cosine, snippet, source`，未命中的通道为 null。片段截自首个词法命中附近。没有词法命中时取首个非空文本字段开头。

[精确扫描](../../crates/pavodb-analytics/src/rag.rs)在每次调用中复用向量 JSON 的外层数组和归一化缓冲。每个字符串仍须完整解析并独立校验。预算按逐条处理计费。直接调用 `rag.search` 时不建立邻接表，仍逐条检查投影内的关系、方向、有效期和权重。[公开投影](../../crates/pavodb-analytics/src/projection.rs)、`rag.context` 和 `rag.global` 继续保留邻接表。

没有来源配额时，`rag.search` 和 `rag.context` 只需要最终前 `topK` 项，可以先选择再排序。双路各自的完整排名、来源配额的补位范围和社区汇聚的输入不受这一截取影响。见[同分、配额和投影预算对照](../../crates/pavodb-analytics/src/rag/tests.rs)。

一份文档拆成许多节点时，使用 `{"query":"树冠覆盖","topK":5,"maxPerSource":1,"sourceField":"documentId"}` 让后续文档有机会入选。配额在全部命中节点之间共享，按来源字段的字符串或整数精确分组，字符串 "1" 与整数 1 分开计。缺失、空值和全空白字符串不占名额。开启配额时，命中节点上该字段的其余类型会报错。配额只筛选检索起点，不限制展开得到的邻居、关系证据或社区成员资格。

## 三、上下文与边界

`rag.context` 按检索顺序做多源广度优先展开。默认沿出边，反向查证时传 `directed: false`。通用 `nodeLabels` 和 `edgeLabels` 限制整个投影，不能用它们代替仅筛起点的 `seedLabels`。每个节点只保留首次发现的最少跳数路径，同跳时先按种子排名再按邻接顺序。平行边只保留其中一条。边权不影响路径选择。

输出列为 `nodeId, label, seedId, hops, score, snippet, nodeIds, edgeIds, evidence, source`。分数继承起点。路径按遍历方向排列，证据对象里的 `source`、`target` 为原边的起终点 ID。证据文本取自 `evidenceField` 指定的字符串属性，默认 evidence。行尾 `source` 为当前节点的来源属性。

- `hops` 默认 1，范围 1 至 8。`maxNodes` 默认 40，范围 1 至 1000，包含起点。
- `maxChars` 默认 4096，范围 1 至 65536。按行先消耗节点片段再消耗各边证据，允许截断。计数单位为 Unicode 码点，来源、标签和结构化元数据另计。送入模型前仍需校验实际 token 数和来源可见性。
- 每次精确扫描候选节点，向量检索成本随节点数和向量维度增加。未提供持久化倒排、近似近邻索引或模型推理。非法选项、向量维度错误或属性编码损坏会拒绝请求。超出工作或内存估算预算返回错误，取消在检查点生效。
- 集中回归入口为 `cargo test --locked -p pavodb-analytics rag::`。见[排序、方向、截断和失败用例](../../crates/pavodb-analytics/src/rag/tests.rs)。

## 四、按社区汇聚证据

要从多份文献中找出不同主题的证据，使用 `CALL rag.global($options) RETURN *`。下例在[文章图](../../examples/knowledge.cypher)中只检索主题名，通过无向 `Mentions` 投影找出所在社区内的文章引用。

```json
{
  "options": {
    "query": "树冠覆盖 城市热岛",
    "seedLabels": ["Topic"],
    "edgeLabels": ["Mentions"],
    "directed": false,
    "topK": 3,
    "perCommunity": 2,
    "maxEvidence": 5,
    "maxChars": 1800
  }
}
```

1. 先按第二节计算节点排名，套用可选来源配额。对同一投影中的所有节点运行 [Louvain](04-communities.md)。`nodeLabels`、`edgeLabels`、`asOf` 同时约束投影与证据。`seedLabels` 只约束检索候选。`resolution`、`maxIterations`、`maxLevels`、`weight` 沿用该算法的规则和默认值。
2. 对各社区内的命中节点按总榜顺序取前 `perCommunity` 项，默认 3，范围 1 至 32。社区分数为这些节点的全局名次倒数之和，名次从 1 起，节点同分时并列，例如 1、1、3。社区按分数降序，平局按社区 ID 升序。最多返回 `topK` 个有命中的社区。分数是排序依据，不表示事实可信度。纯向量查询可先设 `minCosine` 排除低相似度节点。
3. 对每个入选社区，在命中代表节点的一跳邻接中按代表排名和邻接顺序选取组内正权关系。`maxEvidence` 默认每组 5 条，范围 1 至 64。分组忽略方向，证据默认只沿出边，`directed:false` 同时允许入边。按关系物理 ID 去重，平行边分别保留。跨社区引用可单独用 `rag.context` 查证。

| 返回列 | 含义 |
|---|---|
| `communityId, size, matchCount` | 社区内最小物理节点 ID、全组大小、来源筛选后的组内命中数。命中数包含未选作代表的节点 |
| `score, converged` | 社区分数和本次全图 Louvain 是否收敛。社区划分随投影和数据变化，不要把 ID 当作持久主题键 |
| `matches` | 代表节点数组，含 `rag.search` 的字段及全局名次 `rank` |
| `evidence` | 组内关系数组，含 `edgeId, label, source, target, text` 和代表 `memberId`、邻居 `peerId, peerLabel, peerSource`。`source, target` 始终为原始方向的物理节点 ID |

沿用第三节的 `evidenceField` 与 `maxChars`。所有社区共享字符上限，每组先取代表片段，再取关系证据。预算耗尽时保留当前组所有计分节点的身份与排名，后续片段可能为空，停止继续取边和输出下一组。`topK` 不减少精确扫描和全投影分组的开销。返回内容用于调用方组织摘要和核对出处，未调用生成模型。
