# PavoDB 单语句解析原型

> **维护提示** — 随语法树、方言或解析预算变化更新
> **最后验证** — 2026-12-19（设计复核，运行结果见集成台账）

## 一、语法入口

`pavodb_language::parse(&str)` 接受一条语句和可选的末尾分号。词法扫描器以原文切片定位，递归下降解析子句，按优先级构造表达式。解析失败返回 `parse` 阶段及从零开始的 UTF-8 字节偏移。仅依赖 `pavodb-contracts`。参数在语法树中保留名字，绑定阶段再查值。

下列语句应分别传入。最后一条的 `$id` 需另行绑定。

```cypher
CREATE NODE TABLE V(id INT64, PRIMARY KEY(id));
CREATE REL TABLE E(FROM V TO V);
MATCH (a:V {id:$id})-[:E* TRAIL 1..3]->(b) RETURN b.id ORDER BY b.id;
```

## 二、语法范围与限制

- 支持节点和多端点关系表、`CALL name(...) RETURN *`、`[OPTIONAL] MATCH`、`WHERE`、`UNWIND`、`WITH`、`CREATE`、单模式 `MERGE`、`ON CREATE SET`、`ON MATCH SET`、`SET`、`REMOVE`、`[DETACH] DELETE`、`RETURN`、去重、排序与分页。
- 支持匿名和具名模式、双向遍历、区间、`WALK`、`TRAIL`、`ACYCLIC`、`SHORTEST` 与 `ALL SHORTEST`。表达式可包含参数、带符号 64 位整数、有限浮点值、布尔值、空值、字符串、列表、属性、函数调用及基本运算。双反引号转义标识符中的反引号。
- 单句上限 1 MiB、65,536 个词法单元。每个模式至多 64 段关系。单个表达式最多 32 层解析调用和 64 个中缀或后缀运算符。超限直接报错。
- 未覆盖批量脚本、子查询、`UNION`、整张属性映射的替换、复杂类型定义、通用映射表达式或完整方言切换。语法接受不保证类型、函数或路径语义受支持，实际能力以绑定、执行和差分记录为准。

过程名允许用点分隔命名空间，例如 `CALL algo.pagerank($options) RETURN *`。参数可通过宿主提供的对象传入。具体过程名和参数由调用方检查。属性赋值只接受 `变量.字段 = 表达式`，清空字段可写 `REMOVE 变量.字段`。`MERGE` 最多含一个创建分支和一个匹配分支，两个分支顺序不限。见[更新示例](../execution/README.md)。

## 三、集中回归

在仓库根目录执行 `cargo test --locked -p pavodb-language`。见 `tests/grammar.rs` 中的表声明、Unicode、数值边界、路径模式、优先级、错误位置和资源上限用例。
