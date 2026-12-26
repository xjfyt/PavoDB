# PostgreSQL 与 pgvector

> **维护提示** — 改执行计数、近邻检索或召回统计时复核
> **最后验证** — 2026-12-26

## 一、执行代价

[PostgreSQL 18 EXPLAIN](https://www.postgresql.org/docs/18/sql-explain.html)区分生成计划与实际执行，允许在需要行数时关闭逐节点计时。PavoDB 目前的[按需解释计划](../../../crates/pavodb/DISK_QUERY.md)是估计值。[下一轮建议](../../09-archive/plans/2026-12-26-verified-workloads.md)另设显式只读测量，先核对行数、读键与预算，再评估计时扰动。没有增加可执行写语句的解释命令。

## 二、检索质量

[pgvector 0.8.1](https://github.com/pgvector/pgvector/blob/v0.8.1/README.md#monitoring)建议用精确结果监测近似召回。PavoDB 的[检索样本](../../04-modules/12-knowledge-search.md)已用相同可见范围的精确扫描作对照。本轮扩至两档，逐项核对来源、修订和共同命中的分数，同时独立验证撤权与恢复。未运行 PostgreSQL 性能对比，也未采用其存储格式或索引源码。
