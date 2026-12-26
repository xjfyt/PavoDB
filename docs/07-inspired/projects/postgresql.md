# PostgreSQL 与 pgvector

> **维护提示** — 改执行计数、近邻检索或召回统计时复核
> **最后验证** — 2026-12-26

## 一、执行代价

[PostgreSQL 18 EXPLAIN](https://www.postgresql.org/docs/18/sql-explain.html)区分生成计划与实际执行，允许在需要行数时关闭逐节点计时。PavoDB 的[按需解释计划](../../../crates/pavodb/DISK_QUERY.md)仍只返回估计。显式只读 `profile` 在同一次执行中保留估计、读键、结果行与预算实耗。只有请求 `timing` 才额外记录首行产出和同步回调等时段。[磁盘会话](../../11-hosts/03-disk-session.md)中的回调包含输出和等待确认，应用实际接收时间另计。通过[同一输入的开关对照](../../../tools/bench/workload.md)检查计数开销。没有增加可执行写语句的解释命令。

## 二、检索质量

[pgvector 0.8.1](https://github.com/pgvector/pgvector/blob/v0.8.1/README.md#monitoring)建议用精确结果监测近似召回。PavoDB 的[检索样本](../../04-modules/12-knowledge-search.md)已用相同可见范围的精确扫描作对照。固定两档供应商，独立生成同一组 200 条查询，对 `ef=16/64/256` 分别核对来源、修订、共同命中的分数和遗漏。每次授权变更都先检查旧视图失效，重放与恢复另验。未运行 PostgreSQL 性能对比，也未采用其存储格式或索引源码。

## 三、同一会话的重复查询

[PostgreSQL 18 PREPARE](https://www.postgresql.org/docs/18/sql-prepare.html)将预备语句限定在会话内，相关对象定义改变时可能重新分析和规划。PavoDB 的[后续实验](../../09-archive/plans/2026-12-26-next-experiments.md)只考虑在同一会话复用未绑定语法树。每次都按当前参数、目录和快照重新绑定，单独检查预算、取消和失效。尚未在磁盘查询路径加入缓存，也未复用 PostgreSQL 的执行计划。
