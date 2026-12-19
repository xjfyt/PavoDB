# PavoDB 单语句解析原型

> **维护提示** — 随语法树、方言或解析预算变化更新
> **最后验证** — 2026-12-19（设计复核，运行结果见集成台账）

## 一、语法入口

会话调用 `pavodb_language::parse_compound(&str)`，接受一条单分支或联合语句和可选的末尾分号。底层 `parse(&str)` 保留单分支入口，遇到联合语句会拒绝。词法扫描器以原文切片定位，递归下降解析子句，按优先级构造表达式。解析失败返回 `parse` 阶段及从零开始的 UTF-8 字节偏移。仅依赖 `pavodb-contracts`。参数在语法树中保留名字，绑定阶段再查值。`parameter_names(&str)` 用相同词法规则提取并排序去重参数，识别反引号转义，忽略注释、字符串和标识符中的美元符。它不验证整句语法。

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
- 未覆盖批量脚本、子查询、整张属性映射的替换、复杂类型定义、通用映射表达式或完整方言切换。语法接受不保证类型、函数或路径语义受支持，实际能力以绑定、执行和差分记录为准。

过程名允许用点分隔命名空间，例如 `CALL algo.pagerank($options) RETURN *`。参数可通过宿主提供的对象传入。具体过程名和参数由调用方检查。属性赋值只接受 `变量.字段 = 表达式`，清空字段可写 `REMOVE 变量.字段`。`MERGE` 最多含一个创建分支和一个匹配分支，两个分支顺序不限。见[更新示例](../execution/README.md)。

## 三、联合查询

用 `UNION` 合并只读分支并按整行去重。用 `UNION ALL` 保留各分支内和分支间的重复行。下例对第一条绑定 `{"ids":[1,1,2],"more":[2,3]}`，得到列 `key` 和三行 1、2、3。第二条返回两行 1。

```cypher
UNWIND $ids AS n RETURN n AS key UNION UNWIND $more AS m RETURN m;
RETURN 1 AS key UNION ALL RETURN 1 AS other;
```

- 一条语句最多 256 个分支，所有分支共用词法上限、参数、事务快照与查询预算。每支有独立的变量作用域，`ORDER BY`、`SKIP`、`LIMIT` 仅作用于所在分支。输出按分支顺序追加，去重保留首次出现的整行。结果仍需物化。
- 绑定阶段先检查全部分支，再执行。按投影顺序核对列数和已知类型，列名采用首支的名称。即使零行也会展开通配列。可跨标签合并同类节点或关系；INT64 与 DOUBLE 分开，NULL 可与其他类型合并。动态列在执行时按非空值的顶层类型校验，不递归比较列表元素类型或映射结构。去重比较完整值，含列表、对象和 NULL。
- 每支都应为以 `RETURN` 结束的只读查询。暂不支持与 `CALL`、DDL 或更新分支组合。混用两种联合操作返回 `bind` 错误。任一分支失败均不返回部分结果，显式事务执行失败后须回滚。

## 四、集中回归

在仓库根目录执行 `cargo test --locked -p pavodb-language` 和 `cargo test --locked -p pavodb --test union`。联合查询的[执行用例](../../crates/pavodb/tests/union.rs)覆盖列类型、作用域、事务和预算。见 `tests/grammar.rs` 中的表声明、Unicode、数值边界、路径模式、优先级、错误位置和资源上限用例。
