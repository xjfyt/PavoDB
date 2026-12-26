# PavoDB 查询执行原型

> **维护提示** — 路径语义、执行预算、写事务接口及样例变化时更新
> **最后验证** — 2026-12-26

## 一、接口与复现

`src/lib.rs` 接收已绑定的查询。只读查询走 `read`，直接借用快照。写查询走 `execute`，只允许传入未提交的事务私有图。调用者负责提交或出错后丢弃更改。DDL 和内省调用由上层处理。

集成后在仓库根目录执行 `cargo test --locked -p pavodb-execution`。其中 `tests/query.rs` 使用合成数据直接调用解析器与执行器，未经过绑定器和磁盘存储。两点环的最小复现逐条执行如下语句。

```cypher
CREATE NODE TABLE V(id INT64, PRIMARY KEY(id));
CREATE REL TABLE E(FROM V TO V);
CREATE (:V {id:1}), (:V {id:2});
MATCH (a:V {id:1}), (b:V {id:2}) CREATE (a)-[:E]->(b), (b)-[:E]->(a);
MATCH (a:V {id:1})-[:E*1..3]->(b:V) RETURN b.id ORDER BY b.id;
```

期望为三行，依次是 1、2、2。边按身份保留，平行边分别计数，同一条自环有向展开一次，无向匹配保留两种方向。

## 二、语义与限制

只读相关子查询复用外层快照、参数、取消句柄、工作量与物化预算。起点只查已绑定节点或指定主键，按可达路径展开候选。每个候选单独检查过滤条件。`EXISTS` 在第一个通过过滤的候选处结束判断，`COUNT` 计入所有匹配路径，包括平行边。无候选时分别返回假和零。展开仍受物化预算约束。见[绑定限制](../binder/README.md)和[执行回归](../../crates/pavodb/tests/read_subquery.rs)。

```cypher
MATCH (a:V)
WHERE EXISTS { MATCH (a)-[:E]->(b) WHERE b.id > 1 }
RETURN a.id, COUNT { (a)-[:E]->() } AS outgoing;
```

- `src/traversal.rs` 优先复用已绑定节点。显式标签加主键属性、主键等式、`id(n)` 等式和独立主键 `IN` 小集合可触发定位。小集合至多为节点总数与 256 的较小者，按物理身份去重排序，浮点比较回退扫描。所有候选复核完整 `WHERE`。按书写顺序连接各模式。整个 `OPTIONAL MATCH` 包含其过滤器，无匹配时补齐空值。
- [右端定位](src/traversal/endpoint.rs)用于单段定长关系的静态模式。左端没有更直接的定位方式时，右端已绑定实体、主键或内部身份可以反向查邻接。按原起点、方向和边身份恢复输出顺序，保留平行边和自环重数。会影响错误顺序的动态模式属性限制过滤下推。高入度终点仍会消耗排序空间。
- [定长扩展](src/traversal/fixed.rs)用可复用的邻接栈和引用绑定，完整匹配后才复制命名变量。限展开后至多 64 跳、无路径变量、边与终点使用静态属性的定长链，可含匿名正定长 WALK。动态属性、命名路径、关系数组等走通用遍历。同一条 `MATCH … RETURN` 只有一个非可选模式、起点由标签和静态主键定位时，普通定长链可以在得到 `SKIP + LIMIT` 个完整匹配后停止。页长为零时无需展开邻接。要求页界为非负整数字面量或参数，直接读取终点属性，无过滤、排序、去重和聚合。提前结束前访问的边和复制的行照常计费。后续行可能产生求值错误时仍保留完整执行。
- [融合扫描](src/scan.rs)覆盖单模式、无过滤的节点计数、非空属性计数和单跳关系计数。节点表复用主键基数，端点由模式确定时可复用关系标签直方图。重复端点变量、属性约束等回到通用路径。只返回节点或属性的简单扫描直接生成结果，安全的无序分页可提前停止。直接按属性排序时可以借用未投影的键，优先解析投影别名，只复制最终页的返回值。计算表达式或可能隐藏求值错误的语句回到通用路径。
- [单节点过滤](src/scan/predicate.rs)可直接读取借用的标量属性，处理比较、空值测试、三值逻辑与类型明确的字符串条件，按匹配结果计数或投影。主键和内部身份查找优先。动态算术、函数、未证明安全的表达式保留通用路径，不通过分页跳过潜在错误。
- [分页](src/expr/order.rs)对有非负整数常量或参数页界的 `ORDER BY … LIMIT` 保留候选，令 k 为跳过行数与页长之和。积累到 2k 行时筛到 k 行，最终只排序所需页，同键按输入序号处理。复杂页界可能先收集全部行。上游通用行、分组、去重和累计预算仍独立计量。
- [主键连边](src/link.rs)处理两个独立主键匹配后紧接单边创建的语句，前面可有一个 `UNWIND`。借用参数列表，仅保存输入位置与两端身份，跳过缺失端点，保留重边、自环和方向。取 `row.key` 时，NULL 或映射缺键得到 NULL，数字、布尔、字符串或列表会触发执行错误并撤销整句。启用时态特性后，读取日期等值的组件与通用表达式共享类型检查和预算。见[连边回归](../../crates/pavodb/tests/links.rs)。
- [有界变长路径](src/traversal/paths.rs)按段逐层枚举。每次扩展记录前驱位置和借用的实体，按需重建命名路径和关系数组。单链的前驱空间随步数线性增长，分支图仍可能产生大量候选。检查重复节点或边也消耗工作预算。`WALK` 允许重复，`TRAIL` 在单段内禁止重复边，`ACYCLIC` 在单段内禁止重复节点，起点也计入。两点环的 `ACYCLIC` 因此只返回 2，与 Ladybug 0.21.2 先期样本存在差异。
- `SHORTEST` 按目标保留首次发现的路径，`ALL SHORTEST` 保留等长路径。先求最短距离再判断长度下限，起点距离为零。边标签与边属性在扩展前过滤，`WHERE` 在选路后过滤。仅最短路径可以省略上限。路径含 `_nodes` 和 `_rels`，变长关系变量为边数组。
- `src/writes.rs` 在同一事务中按完整模式执行 `MERGE`。创建关系要求指定方向与单跳。删除先合并重复身份、先删边再删节点。普通删除仍受邻边约束。
- `src/expr.rs` 负责表达式及投影。执行按子句物化行，遍历队列保留路径引用。扫描、行与路径展开使用共享工作预算和累计分配估算。估算不能替代进程内存上限。尚无磁盘溢写或代价优化。

## 三、更新实体属性

[更新执行](src/updates.rs) 接收绑定计划。先建节点表，再依次运行下列语句。两次合并分别创建和匹配同一节点，引用数从 1 变为 2，清空名称不删除节点。

```cypher
CREATE NODE TABLE Paper(id INT64, title STRING, cites INT64, PRIMARY KEY(id));
MERGE (p:Paper {id:1}) ON CREATE SET p.title='城市公园', p.cites=1 ON MATCH SET p.cites=p.cites+1 RETURN p.cites;
MERGE (p:Paper {id:1}) ON CREATE SET p.title='城市公园', p.cites=1 ON MATCH SET p.cites=p.cites+1 RETURN p.cites;
MATCH (p:Paper {id:1}) REMOVE p.title RETURN p.id, p.title;
```

- 支持节点和关系的已声明非主键字段。`REMOVE p.title` 与 `SET p.title=NULL` 都保留列结构。未匹配的可选目标为 NULL 时跳过该项。
- `SET n = {a:1}` 与 `SET n += {a:1}` 都只写给出的字段。一个字面量内所有表达式读取同一份更新前的行，因此 `SET n += {a:n.b,b:n.a}` 可以交换两列。对象参数和逐行映射使用 `+=`。静态已知的表及字段在绑定阶段检查，动态字段在实际写入时检查。任何行失败都会撤销整句。见[字段更新回归](../../crates/pavodb/tests/patches.rs)。
- 按输入行顺序执行，每行按赋值书写顺序更新。前一项写入可被后一项读取。多行命中同一实体会逐行更新。子句结束后变量、直接别名与路径展示最终属性。可确定来源的一层实体或路径列表会同步刷新。先前投影出的标量、普通列表和映射保留投影时的值。详见[实体来源](../binder/README.md)。
- `MERGE` 命中完整模式时，对每条匹配执行 `ON MATCH SET`。未命中时创建模式并执行 `ON CREATE SET`。事务失败须回滚。请用 [更新用例](tests/updates.rs) 复核读写分类、主键约束、重复行和路径。
- 节点与关系模式中的 `DOUBLE` 属性按数值精确匹配整数。例如已存的 `1.0` 可由 `{cost:1}` 匹配，`9007199254740992.0` 与 `9007199254740993` 则不相等。模式中的 `INT64` 属性仍要求整数，已知浮点输入在绑定时拒绝，动态浮点输入不命中。NULL 属性条件不命中。
- `MERGE` 创建节点或关系时，若模式中显式提供的属性值为 NULL，或整数无法由目标 `DOUBLE` 字段精确表示，返回 `constraint` 并撤销整句，避免重试产生重复关系。可省略可空字段，或在 `ON CREATE SET` 中赋 NULL。普通 `CREATE` 和 `SET`（包括 `ON CREATE SET`）仍按字段类型转换，可能舍入。见[数值模式回归](../../crates/pavodb/tests/numeric_patterns.rs)。

## 四、标量函数与数据清洗

默认构建不启用时态类型。按需启用 `pavodb/temporal` 或 `pavodb-runner/temporal` 后，可使用[时态值与 JSON 回导](TEMPORAL.md)。

[列表量词](tests/quantifiers.rs)逐元素检查谓词，共享查询的取消和工作预算。空列表上 `all` 与 `none` 返回真，`any` 与 `single` 返回假。输入为 NULL 时四者均返回 NULL。遇到足以决定结果的值就停止，例如 `single` 在第二个真值处返回假。无法确定结果且有未知项时返回 NULL。输入表达式本身仍须先求值。

列表推导式先过滤再投影，例如 `[x IN [0,1,2] WHERE x > 0 | 4/x]` 得到 `[4,2]`。列表相加只拼接一层，标量和列表相加时把标量作为单个元素放到对应一侧。任一侧为 NULL 时结果为 NULL。输出元素计入物化预算。`rand()` 每次求值返回位于 [0, 1) 的伪随机双精度数，适用于采样，结果不保证重放一致。

只读语句开头的 `UNWIND range(起点,终点[,步长]) AS n` 紧邻只传递 `n` 的 `WITH` 或 `RETURN` 时，若区间和分页参数均为整数字面量或绑定参数，可只生成 `SKIP + LIMIT` 范围内的前缀。仍须校验零步长、物化预算和取消。含排序、去重、过滤、计算、分组、写操作或多行输入的路径保留完整求值。见[标量与分页回归](tests/scalars.rs)。

```cypher
RETURN all(x IN [1,2] WHERE x > 0), single(x IN [null,1,1] WHERE x = 1);
```

以下语句分别返回两行整数 3、7 和一行列表 `[5,3,1]`。可在无表的内存图执行。

```cypher
UNWIND split(' 3,未知,7 ', ',') AS raw WITH toInteger(trim(raw)) AS id WHERE id IS NOT NULL RETURN id ORDER BY id;
RETURN reverse(range(1,5,2)) AS ids;
```

| 类别 | 函数与约定 |
|---|---|
| 字符串 | `toLower`、`toUpper` 兼容本库的 `lower`、`upper`。另有 `trim`、`ltrim`、`rtrim`、`reverse`、`left(s,n)`、`right(s,n)`、`substring(s,start[,length])`。下标从零开始，按 Unicode 标量计数，超出末尾截断，负数报错 |
| 拆分与替换 | `split(s,delimiter)` 保留空字段，空分隔符按 Unicode 标量拆分。`replace(s,from,to)` 替换所有不重叠匹配，空模式在每个字符边界插入 |
| 列表 | `head`、`last` 在空列表返回 NULL，`tail` 去掉第一项，`reverse` 反转顺序。`range(start,stop[,step])` 包含可达终点，默认步长 1，反向需负数，方向不符返回空列表，零步长报错 |
| 图与映射 | `keys` 返回字段名，`properties` 返回节点、关系或映射的字段映射。两者省略以下划线开头的保留字段，保留可空列。`isEmpty` 判断字符串、列表或映射是否为空 |
| 类型转换 | `toInteger` 接受十进制数字字符串、布尔和数值，向零截断小数。文本允许小数点和十进制指数，按位换算，避免先转浮点损失整数精度。`toFloat` 接受数值及有限浮点文本。`toBoolean` 接受布尔、整数和不区分大小写的 true/false 文本，整数以零为假。文本先去首尾空白，格式非法或超出范围返回 NULL |
| 数值 | `abs`、`sign`、`sqrt`、`floor`、`ceil`、`round`。后三种取整返回浮点，`round` 的半值向正无穷取整。整数绝对值溢出和非有限运算报错 |

面向原版查询的独立入口包括 `substr(s, start, length)`（从 1 开始，非正起点或长度取空串）、`string_split`（忽略空片段，拒绝空分隔符）、`list_extract(list, i)`（从 1 开始，负数从末尾倒数，零及越界报错）、`list_reverse` 和 `round(n, digits)`（小数位范围 −308 到 308，半值远离零，浮点中间结果溢出报错）。移植时注意 `substring` 仍从零开始，`split` 仍保留空片段。完整对照见[表达式探针](../../tools/conformance/expressions.py)。

[函数执行](src/expr/scalars.rs) 沿用 NULL 传播，任意实参为 NULL 时返回 NULL。`coalesce` 仍只计算到首个非空值。动态类型不匹配在执行阶段报错。读写表达式、排序、聚合和分页共享语句预算。范围生成、拆分和替换在展开前检查估算空间，外层使用 `size` 或 `head` 仍会物化内部结果。独立调用表达式时可用 `eval_with_budget` 传入预算。`eval` 和 `props` 仍可直接调用，每次采用默认预算。回归入口见[标量测试](tests/scalars.rs)。

## 五、比较谓词与排序

投影去重、聚合去重和分组按值比较。精确相等的整型与浮点数占一个分组，列表和映射递归比较。分组时两个 NULL 属于同一组。聚合参数为 NULL 时不计入结果，`count(*)` 则包括所有行。空输入无分组键时 `count`、`sum` 返回 0，`collect` 返回空列表，`avg`、`min`、`max` 返回 NULL。去重键和分组键计入物化预算。见[聚合回归](tests/aggregates.rs)。

[映射和列表访问](tests/containers.rs)采用零基列表下标，负数从尾部倒数，越界或映射缺键返回 NULL。切片 `xs[from..to]` 左闭右开，超界时截到首尾，反向区间为空列表。显式 NULL 边界返回 NULL。下标要求列表使用整数、映射使用字符串。`list_extract` 保留原有一基约定。

普通映射按键集合和对应值递归比较。键集合不同或存在确定不等的值时返回假。其余比较含未知值时返回 NULL。含下划线开头的保留字段的对象仍按完整 JSON 记录比较，实体的可空列不影响同一快照下的记录自比较。

[表达式](src/expr.rs)和[融合扫描](src/scan/predicate.rs)共用比较谓词。范围比较 `<`、`<=`、`>`、`>=` 对两个数、两个字符串、两个布尔值或两个列表求值。不同类别、任一输入为 NULL 或输入为对象时，范围结果为 NULL。等值与成员判断沿用独立的三值逻辑。例如 `'8' = 8` 为假，`'8' < 8` 和对后者取反均为 NULL。

列表按位置逐项比较，遇到首个不等或不可比较的元素对就停止。公共前缀相等时较短者在前。每对实际比较的元素计一步预算。列表参数按引用读取。排序和极值聚合仍需要跨类型全序，列表、映射按结构递归比较。不能用这种顺序推断范围谓词的结果。

[比较回归](tests/compare.rs)覆盖嵌套列表、数字精度、混合类型、逻辑取反与提前停止。下表只列 macOS arm64 上经[原版进程](../../tools/conformance/reference.py)分别执行的标量样例。迁移时应显式转换类型，并根据用途处理 NULL。JSON 值无法表示 NaN，PavoDB 对产生非有限浮点数的运算仍报执行错误。

| RETURN 表达式 | PavoDB | Kuzu 0.11.1 | Ladybug 0.21.2 |
|---|---|---|---|
| `[7,10]>[7,2]` | true | true | true |
| `[9,4]>[9]` | true | true | true |
| `[7,null]<[7,1]` | NULL | false | false |
| `'8'<5` | NULL | false | false |
| `5>'3'` | NULL | true | true |
| `9007199254740993>9007199254740992.0` | true | false | false |
