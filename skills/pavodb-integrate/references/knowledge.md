# 图算法、证据与本体

## 发现与定位

运行 `CALL pavo.tables() RETURN *` 读取表、主键和端点，`CALL table_info('Topic') RETURN *` 查看列。查询 `MATCH (n:Topic) RETURN id(n) AS nodeId, n.id AS businessKey LIMIT 10` 区分物理身份和业务键。边保留独立身份，平行边和自环影响重数。对照 `docs/04-modules/` 中各过程的输入、方向和权重限制。

以 `CALL algo.dijkstra($options) RETURN *` 绑定参数。Python `db.call` 或 Rust `Session::call` 直接传内层选项。下例适用于 `examples/knowledge.cypher`。

```json
{"options":{"source":{"label":"Paper","key":3},"target":{"label":"Paper","key":2},"edgeLabels":["Cites"]}}
```

用 `algo.pagerank` 排序相关节点，`algo.wcc` 检查孤立子图，`algo.louvain` 做探索性分组。`weight` 指关系属性名，稀疏或非数值权重需先处理。`asOf` 是由应用统一单位的整数时刻，过滤半开区间 `[validFrom,validTo)`。启用前核对字段类型，避免误把检索时间当作版本快照。

## GraphRAG

1. 在节点存 `name`、`text`、`source` 和业务键。在关系存 `evidence`，指向可复查的页码、段落或原文位置。
2. 用 `rag.search` 验证种子。`rag.context` 绑定 `{"query":"树冠覆盖","seedLabels":["Topic"],"edgeLabels":["Mentions"],"directed":false,"topK":1,"hops":1,"maxChars":1800}`。原例是文章指向主题，必须保留入边才能找到文章。主题和正文可能都含检索词，限定主题作为起点可避免唯一的起点被一篇文章占用。用示例核对两篇文章的证据“图 1”和“第 6 页”。
3. 如有同一模型生成的向量，可把 JSON 数组编码为节点的 `embedding STRING` 或按物理 ID 传 `vectors`，查询传 `vector`。词项与向量联合时按排名融合。保留原始来源，不能将分数当作事实可信度。按 `nodeIds`、`edgeIds`、`evidence` 回查，再将限定长度的片段交给生成模型。

4. 跨主题概览用 `rag.global`，设置 `perCommunity`、`maxPerSource` 和 `maxChars`，分别检查社区证据与 `converged`。它返回材料，摘要由调用方撰写。Rust 中多次查询固定节点表可以建立 BM25 与 HNSW 索引，按 `docs/04-modules/07-indexed-search.md` 核实快照，向量近邻应用精确扫描抽查。

## 本体

用 `ontology.types` 和 `ontology.hierarchy` 查分类，`ontology.infer` 按显式配置应用反向、对称、传递和关系链规则，`explain:true` 提供证明步骤。`ontology.validate` 可用 `{"shapes":[{"relation":"Mentions","domain":"Paper","range":"Topic","min":1,"max":2}]}`。违反约束返回行，执行错误不能解读为没有违规。推导不会写回，禁止把完整 OWL 或 SHACL 支持当作前提。
