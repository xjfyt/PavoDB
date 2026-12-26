# 模块总览

> **对应代码** — `crates/pavodb`、`prototypes/`、`tools/`
> **维护提示** — 增删模块或出现实际依赖边时同步更新
> **最后验证** — 2026-12-26

## 一、一次查询

[会话](../../crates/pavodb/src/lib.rs) 解析单条语句，识别写操作，取得适当视图，再针对本次参数和目录绑定。DDL 与目录内省由会话处理，读操作直接借用快照，更新操作仅访问写者的私有图。执行层没有独立提交权限。自动事务在执行和预算检查成功后提交，显式事务交由调用者决定。

| 入口 | 所有权与职责 |
|---|---|
| [公共合同](../../prototypes/contracts/README.md) | 语法树、值、错误、预算、图约束、主键与双向索引 |
| [解析](../../prototypes/language/README.md) | UTF-8 偏移、单句边界与有界表达式 |
| [绑定](../../prototypes/binder/README.md) | 目录、类型、作用域、参数、通配列展开 |
| [执行](../../prototypes/execution/README.md) | 主键查找、过滤、路径、变更、聚合与结果物化 |
| [持久化](../../prototypes/storage/README.md) | 写者互斥、读快照、文件锁、同步发布、v2 容量校验与按需记录读取 |

[磁盘只读查询](../../crates/pavodb/DISK_QUERY.md)复用解析器和绑定器，支持节点扫描、过滤、主键定位、属性索引和受限定向一至两跳。记录读取器可使用[主键和双向邻接索引](../../prototypes/storage/INDEX.md)。限定字段的低内存更新使用独占的 [`PointWriter`](../../prototypes/storage/TRANSACTIONS.md)。普通会话保留完整图，[提交过程](../../prototypes/storage/TRANSACTIONS.md)在磁盘同步期间允许读取上一次已发布的快照。

[逻辑计划](../10-developer-api/00-overview.md)沿用相同快照绑定，公开过滤扫描、右端定位、定长扩展、批量连边和分页等算子。[执行器](../../prototypes/execution/README.md)按语句形状选择融合扫描或通用路径。写者按受影响的身份集合校验小事务，目录变化和无法证明来源的批次回退全检。

常驻查询从标签和主键指定的单个起点展开时，[定长遍历](../../prototypes/execution/src/traversal/fixed.rs)可在凑够一页后停止。仅限单个非可选模式且只返回终点属性，关系不带范围，模式属性与页界使用字面量或参数，没有过滤、排序、去重或聚合。`SKIP` 计入需要读取的匹配数，`LIMIT 0` 无需访问邻接，平行边和自环的重数保持不变。复用预备语句时每次重新计算页界。见[执行预算](../../prototypes/execution/tests/traversal_perf.rs)和[两种读取方式的对照](../../crates/pavodb/tests/disk_query.rs)。

## 二、隔离的工具

[C 动态库](../../crates/pavodb-ffi/README.md)管理跨语言句柄。[HTTP 服务](../11-hosts/01-http.md)持有一个数据库，每个请求单独创建会话，批次成功编码后提交。两者都复用相同的 Rust 事务实现。

[JSONL 运行器](../../prototypes/runner/README.md) 和 [Relate 对照](../../prototypes/adapter/README.md) 各自独占数据库。[差分验证](../../tools/conformance/README.md)、[迁移](../../tools/migration/README.md)、[故障和基准](../../tools/bench/README.md) 通过子进程调用。[可视化](../../prototypes/hosts/README.md) 只在启动时加载一次快照。工具均不进入 Rust 嵌入库的正常依赖图。

## 三、图分析与知识应用

默认启用的 `pavodb-analytics` 在当前会话视图上只读运行，不拉起外部进程。通过 [Rust 与 Cypher](../10-developer-api/00-overview.md)、[Python](../../tools/python/README.md)、[TypeScript](../../tools/typescript/README.md)、[只读 MCP](../../tools/mcp/README.md) 或 JSONL 调用。接入项目时可使用[接入 Skill](../../skills/pavodb-integrate/SKILL.md)。

| 目的 | 过程与输入 |
|---|---|
| 追踪依赖、路线、可达性 | [遍历、最短路和森林](02-paths.md) |
| 找关键节点、个性化排名 | [重要性和中心性](03-rank.md) |
| 找社区、连接分量和关系候选 | [社区与结构分析](04-communities.md) |
| 混合召回、提取来源与路径 | [GraphRAG 检索](05-rag.md) |
| 类型继承、关系闭包与规则校验 | [本体](06-ontology.md) · [RDF 导入与导出](../../tools/rdf/README.md) |
| 身份、修订、双时间与可恢复变更流 | [知识图谱独立扩展](08-knowledge-journal.md) |
| 命名图、双语词表与投影损失 | [RDF 与 SKOS](09-rdf-skos.md) |
| 多条独立证明和撤回重算 | [可见证据推理](10-inference.md) |
| 独立形状与数据图对照 | [SHACL 子集](11-validation.md) · [外部验收](../../tools/semantics/README.md) |
| 变更消费和过期索引拒绝 | [可见范围与检索](12-knowledge-search.md) |
| 固定表的重复检索 | [全文与向量索引](07-indexed-search.md) |
