# 外部项目借鉴台账

> **维护提示** — 对照版本、调研结果或实际采用内容变化时更新
> **最后验证** — 2026-12-27

## 一、来源与边界

路线 B 依赖 redb，路线 A 通过独立实验程序引入 Relate，其他项目用于研究和对照。接入前按版本复核依赖、来源、授权范围、再分发条件和第三方声明。测试清单另记数据许可与哈希。

| 方向 | 记录 |
|---|---|
| 知识图谱与本体 | [语义数据库、属性图与本体产品调研](../09-archive/specs/2026-12-19-knowledge-engines-design.md) · [候选需求及验收](../09-archive/plans/2026-12-20-knowledge-roadmap.md) |
| 文件、脚本与物理存储 | [Kuzu](projects/kuzu.md) · [Ladybug](projects/ladybug.md) · [SQLite](projects/sqlite.md) · [DuckDB](projects/duckdb.md) |
| Rust 语言、执行和存储 | [HelixDB](projects/helixdb.md) · [Relate](projects/relate.md) · [redb](projects/redb.md) |
| 查询对照与验收 | [openCypher](projects/opencypher.md) · [Neo4j](projects/neo4j.md) · [PostgreSQL 与 pgvector](projects/postgresql.md) · [Apache Jena](projects/jena.md) |
| 可视化与桌面工具 | [AtlasGraph](projects/atlasgraph.md) |

[SQLite 的逐次 I/O 失败测试](projects/sqlite.md)与 [redb 的文件后端接口](projects/redb.md)用于本仓的[点写故障复验](../../prototypes/storage/src/tests/point_io.rs)。

## 二、证据使用

记录中的语法样本来自项目初始化前的探索。两版测试目录按出现次数取单行 `-STATEMENT` 后立即跟数字行数断言的样本，限 MATCH、OPTIONAL MATCH、WITH、RETURN、CREATE、UNWIND、MERGE、CALL 起始，忽略含模板标记及分号后接空格的行。样本存在重复，不代表完整方言。M1 需要生成可重放的清单，分别记录解析、语义绑定、执行与最终结果。
