# Neo4j

> **维护提示** — 方言、对照版本和算法范围变化时更新
> **最后验证** — 2026-12-26

## 一、行为参照

重点参考 [MERGE 的完整模式匹配](https://neo4j.com/docs/cypher-manual/current/clauses/merge/)、[路径规则](https://neo4j.com/docs/cypher-manual/current/patterns/match-modes/)、[最短路径](https://neo4j.com/docs/cypher-manual/current/patterns/shortest-paths/)及[约束](https://neo4j.com/docs/cypher-manual/current/schema/constraints/)。这些是动态文档。首个实测对照为 Community 5.26.12，服务器默认 Cypher 5，使用官方 Python 驱动 6.0.3，协商 Bolt 5.8。仅检查[固定样本](../../../tools/conformance/README.md)和[驱动行为](../../../tools/conformance/BOLT.md)，未启用企业扩展。必须在报告中同时标明发行版、语言版本、社区或企业范围。

## 二、后续对照

[图算法](https://neo4j.com/docs/graph-data-science/current/algorithms/)和[混合检索](https://neo4j.com/docs/neo4j-graphrag-python/current/user_guide_rag.html)属于可选能力研究。图算法、Cypher 和 Bolt 分开验收。当前没有协议或功能对等承诺。

## 三、两端已知的关系与结果消费

2026-12-26 查阅 [Cypher 当前算子表](https://neo4j.com/docs/cypher-manual/current/planning-and-tuning/operators/) 和 [4.4 算子说明](https://neo4j.com/docs/cypher-manual/4.4/execution-plans/operators/)。当两个端点都已知时，`OptionalExpand(Into)` 可从度数较小的一端寻找关系。这次把选取较短邻接的一般思路用于[普通图导入](../../../crates/pavodb/src/import.rs)。PavoDB 按来源比较出度与不同目标的入度总和，合并可复用的反向扫描，仍核对方向、标签、平行边、原始行号和预算。这项改动没有增加新的 Cypher 算子或 OPTIONAL MATCH 语义。实测见[九组对照](../../08-progress/14-import-audit-and-inference.md)。

[Bolt 消息说明](https://neo4j.com/docs/bolt/current/bolt/message/)把结果流是否结束与事务状态分开。[Python 事务说明](https://neo4j.com/docs/python-manual/current/transactions/)也要求可能重试的事务函数满足幂等条件。PavoDB 本地磁盘会话另有[逐批应答与提交不明合同](../../11-hosts/03-disk-session.md)。本轮核对列头、修订号和终态，断连后先重开核对结果，未引入无人确认的写入重试。上述两份动态文档仅用于设计复核，运行证据按本仓实际协议分别登记。
