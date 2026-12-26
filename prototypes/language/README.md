# PavoDB 单语句解析原型

> **维护提示** — 随语法树、方言或解析预算变化更新
> **最后验证** — 2026-12-26

## 一、语法入口

`Session::prepare` 调用 `pavodb_language::parse_with_parameters(&str)`，接受一条单分支或联合语句和可选的末尾分号。语法检查通过后复用本次分词产生的位置来提取参数名。只需要语法树的调用仍用 `parse_compound(&str)`。准备时不保留词元、参数值、目录和快照，每次执行仍按当时的上下文绑定。底层 `parse(&str)` 保留单分支入口，遇到联合语句会拒绝。词法扫描器以原文切片定位，递归下降解析子句，按优先级构造表达式。解析失败返回 `parse` 阶段及从零开始的 UTF-8 字节偏移。仅依赖 `pavodb-contracts`。参数在语法树中保留名字，绑定阶段再查值。`parameter_names(&str)` 用相同词法规则提取并排序去重参数，识别反引号转义，忽略注释、字符串和标识符中的美元符。它不验证整句语法。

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
- `all(x IN xs WHERE p)`、`any`、`none`、`single` 必须包含列表表达式与谓词。允许嵌套，共用外层表达式深度和运算符上限。见[量词回归](../execution/tests/quantifiers.rs)。
- 支持 `[x IN xs WHERE p | e]`、`[x IN xs WHERE p]` 和 `[x IN xs | e]`。单独的 `[x IN xs]` 保持只含一个成员判断结果的列表语义。
- 整数字面量支持十进制、`0x` 十六进制和 `0o` 八进制，含符号不得超出 INT64。乘方运算符 `^` 左结合，优先级低于正负号、高于乘除，返回有限 DOUBLE。
- `count`、`collect`、`sum`、`min`、`max`、`avg` 支持单个 `DISTINCT 表达式` 参数。拒绝 `count(DISTINCT *)` 和嵌套聚合。
- 列表、字符串和空值谓词先计算两侧算术表达式，再参与比较和布尔运算。例如 `[1]+2 IN [3]+4` 等价于 `([1]+2) IN ([3]+4)`。索引、属性和切片仍先于算术运算。见[运算符回归](tests/grammar.rs)。
- 支持映射字面量、列表和映射下标、点号取值、列表切片。例如 `RETURN [{n:2}, {n:4}][-1].n` 返回 4。映射键必须是标识符或反引号名称，同一字面量内重复键报错。切片至少指定一侧边界。
- 只读表达式可写 `EXISTS { MATCH (a)-[:E]->(b) WHERE b.id=2 }` 或 `COUNT { (a)-[:E]->() }`。仅接受单个模式和可选 `WHERE`，不接受过程、写入、嵌套子查询、联合或额外投影。起点限制见[绑定规则](../binder/README.md)。
- 未覆盖批量脚本、任意语句子查询、整张属性映射的替换、复杂类型定义或完整方言切换。语法接受不保证类型、函数或路径语义受支持，实际能力以绑定、执行和差分记录为准。

过程名允许用点分隔命名空间，例如 `CALL algo.pagerank($options) RETURN *`。参数可通过宿主提供的对象传入。具体过程名和参数由调用方检查。单字段赋值使用 `变量.字段 = 表达式`，清空字段可写 `REMOVE 变量.字段`。多字段增量更新接受 `SET n = {a:1,b:2}`、`SET n += {a:1}`、`SET n += $props` 或 `SET n += row.props`。对象参数只接受 `+=`。`MERGE` 最多含一个创建分支和一个匹配分支，两个分支顺序不限。见[更新示例](../execution/README.md)。

## 三、联合查询

用 `UNION` 合并只读分支并按整行去重。用 `UNION ALL` 保留各分支内和分支间的重复行。下例对第一条绑定 `{"ids":[1,1,2],"more":[2,3]}`，得到列 `key` 和三行 1、2、3。第二条返回两行 1。

```cypher
UNWIND $ids AS n RETURN n AS key UNION UNWIND $more AS m RETURN m;
RETURN 1 AS key UNION ALL RETURN 1 AS other;
```

- 一条语句最多 256 个分支，所有分支共用词法上限、参数、事务快照与查询预算。每支有独立的变量作用域，`ORDER BY`、`SKIP`、`LIMIT` 仅作用于所在分支。输出按分支顺序追加，去重保留首次出现的整行。结果仍需物化。
- 绑定阶段先检查全部分支，再执行。按投影顺序核对列数和已知类型，列名采用首支的名称。即使零行也会展开通配列。可跨标签合并同类节点或关系；INT64 与 DOUBLE 分开，NULL 可与其他类型合并。动态列在执行时按非空值的顶层类型校验，不递归比较列表元素类型或映射结构。去重比较完整值，含列表、对象和 NULL。
- 每支都应为以 `RETURN` 结束的只读查询。暂不支持与 `CALL`、DDL 或更新分支组合。混用两种联合操作返回 `bind` 错误。任一分支失败均不返回部分结果，显式事务执行失败后须回滚。

## 四、条件表达式

简单式 `CASE x WHEN v THEN ... END` 只计算一次 `x`，按 `=` 逐项比较。通用式 `CASE WHEN 条件 THEN ... END` 只接受布尔条件或空值。两种形式均按顺序选取首个为真的分支。选中结果即使为 NULL 也不再尝试后续分支。无匹配且未指定 `ELSE` 时返回 NULL。判断空值应使用 `IS NULL`，`CASE x WHEN NULL` 不会命中。

```cypher
UNWIND [0, 2, null] AS x
RETURN CASE WHEN x IS NULL THEN 'unknown'
            ELSE CASE x WHEN 0 THEN 'zero' ELSE 'other' END END AS category,
       CASE WHEN x <> 0 THEN 10 / x END AS ratio;
```

- 条件与结果可嵌套，每个 `CASE` 最多 256 个 `WHEN`，各分支共用外层表达式的解析深度和运算符上限。支持 `sum(CASE WHEN ... END)`，分支内部不能直接使用聚合函数。
- 绑定时检查全部分支中的变量、参数和类型。运行时仅求值所需条件和选中的结果。缺参置空模式沿用整个表达式置空的规则。用作变量名的 `CASE` 需加反引号。
- `false AND ...` 和 `true OR ...` 跳过右操作数。`NULL AND false` 为 false，`NULL OR true` 为 true。`IN` 对空列表返回 false，含 NULL 的比较在没有明确命中时可能返回 NULL。列表相等逐项比较，长度或任意元素确定不等时返回 false，否则有未决比较则为 NULL。

## 五、集中回归

在仓库根目录执行 `cargo test --locked -p pavodb-language` 和 `cargo test --locked -p pavodb --test union`。联合查询的[执行用例](../../crates/pavodb/tests/union.rs)覆盖列类型、作用域、事务和预算。见 `tests/grammar.rs` 中的表声明、Unicode、数值边界、路径模式、优先级、错误位置和资源上限用例。

条件表达式的[执行用例](../execution/tests/case.rs)覆盖空值、短路、绑定失败、聚合、参数列表与预算。运行 `cargo test --locked -p pavodb-execution --test case` 和 `cargo test --locked -p pavodb --lib parameters::tests`。
