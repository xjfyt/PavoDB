# Neo4j

> **维护提示** — 方言、对照版本和算法范围变化时更新
> **最后验证** — 2026-12-20

## 一、行为参照

重点参考 [MERGE 的完整模式匹配](https://neo4j.com/docs/cypher-manual/current/clauses/merge/)、[路径规则](https://neo4j.com/docs/cypher-manual/current/patterns/match-modes/)、[最短路径](https://neo4j.com/docs/cypher-manual/current/patterns/shortest-paths/)及[约束](https://neo4j.com/docs/cypher-manual/current/schema/constraints/)。这些是动态文档。首个实测对照为 Community 5.26.12，服务器默认 Cypher 5，使用官方 Python 驱动 6.0.3，协商 Bolt 5.8。仅检查[固定样本](../../../tools/conformance/README.md)和[驱动行为](../../../tools/conformance/BOLT.md)，未启用企业扩展。必须在报告中同时标明发行版、语言版本、社区或企业范围。

## 二、后续对照

[图算法](https://neo4j.com/docs/graph-data-science/current/algorithms/)和[混合检索](https://neo4j.com/docs/neo4j-graphrag-python/current/user_guide_rag.html)属于可选能力研究。图算法、Cypher 和 Bolt 分开验收。当前没有协议或功能对等承诺。
