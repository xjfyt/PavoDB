# Rust 开发者接口

> **对应代码** — `crates/pavodb/src/lib.rs` 与 `crates/pavodb/tests/sessions.rs`
> **维护提示** — 公开类型、查询方言、错误与资源语义变化时更新
> **最后验证** — 2026-12-27

逐批预览、续传和更正见[可恢复导入](02-resumable-import.md)。

## 一、进程内调用

当前为 M2 实验 API。在本仓根目录执行 `cargo run --locked --example cycle`。其他工程可通过 Cargo 路径依赖引入 `crates/pavodb`。一个 `Database` 可以克隆并创建多个会话。最后一个句柄和关联事务结束后释放文件锁。

```rust
use pavodb::{Database, Params, Result, json};

fn main() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))", Params::new())?;
    let insert = s.prepare("CREATE (:V {id:$id})")?;
    s.run(&insert, Params::from_iter([("id".into(), json!(7))]))?;
    let result = s.execute("MATCH (v:V) RETURN v.id AS k", Params::new())?;
    assert_eq!(result.columns, ["k"]);
    assert_eq!(json!(result.rows), json!([[7]]));
    Ok(())
}
```

`prepare` 返回由调用方持有的 `Prepared`。解析语句和提取参数名复用一次分词结果，保留原始 UTF-8 字节位置的错误诊断。每次 `run` 都按当次快照、参数和缺参策略重新绑定。`execute` 每次重新准备语句。`Output` 的列名和行保留顺序及重数，无 `ORDER BY` 的行序不作保证。类型使用 JSON 值，属性支持 INT64、DOUBLE、BOOL、STRING 和非主键 NULL。节点含 `_id` 和 `_label`，边另含 `_src` 与 `_dst`，路径含 `_nodes` 与 `_rels`。物理身份不可作为跨库业务键。

## 二、事务与失败

需要按表、行和字段建立只读事务时，见[按可见范围读取](01-projected-reads.md)。宿主还需按已解析的调用名授权，并在权限变化后废弃旧事务。

- `StoreOptions::new(bytes)?.with_max_open_records(n)` 限制 v2 整库打开时节点和边的总数，超限在解码实体前返回 `budget`。默认只检查逻辑字节。启用计数预查后拒绝 v1。该选项不限制已打开的写入、按需读取或进程内存。
- `PointWriter` 与 `PointSnapshot` 供受信调用方在已建索引的 v2 库上按需修改节点的等长整数。单行使用 `set_i64`，同表同列的 1 至 4,096 个不同主键可用 `set_i64_batch` 原子更新。打开先独占并完整校验。旧快照保持原值。只接受无约束目录中的非主键、非索引、原值非空 `INT64` 字段，修改前后 JSON 编码长度必须一致。详见[按需点写与故障处理](../../prototypes/storage/TRANSACTIONS.md)与[回归](../../crates/pavodb/tests/point_writer.rs)。
- `Database::open(path)` 打开或创建。`create_new` 仅排他新建，`open_existing` 仅独占打开已有库，`is_read_only` 报告句柄是否禁止写入。旧版 v1 始终只读。读事务 `begin(true)` 固定快照。写事务 `begin(false)` 可读己写，已有写者时立即报错。不可嵌套。
- `execute` 和 `run` 默认自动提交。显式事务中执行失败后只能 `rollback` 或放弃会话。执行出错会立即丢弃未提交数据并释放快照或写者，`in_transaction()` 仍为真，直至 `rollback`。宿主在提交前遇到结果编码等外部失败时可调用 `session.mark_rollback_only()` 达到同一效果。它可以重复调用，事务外无副作用。单独调用 `prepare` 只解析文本。显式事务的 `commit` 同步发布，放弃会话丢弃未提交数据。
- `run_with_budget` 接受 `&Budget`。可将克隆传给其他线程调用 `cancel`。执行在检查点停止，提交开始后不支持中断。预算按次新建，克隆共享计数。
- `Error.stage` 区分 `parse`、`bind`、`constraint`、`transaction`、`execute`、`unsupported`、`budget`、`cancelled`、`storage`。进程协议另有 `protocol`。提交结果不明时关闭并重开核对，勿自动重放写入。

## 三、方言

参阅[解析范围](../../prototypes/language/README.md)和[遍历规则](../../prototypes/execution/README.md)。内省入口为 `CALL show_tables() RETURN *`、`CALL table_info('V') RETURN *`、`CALL show_constraints('V') RETURN *` 和 `CALL show_connection('E') RETURN *`。表序号按当前目录排序生成。聚合支持 count、sum、avg、min、max、collect，也可在分组后组合标量表达式。`UNION` 与 `UNION ALL` 支持只读分支，列按位置和类型核对。按[标量函数说明](../../prototypes/execution/README.md)区分方言，例如 `substr` 从 1 开始，`substring` 从 0 开始。

`pavo` 参数与磁盘会话、磁盘导入预览、进程运行器、HTTP 参数和 C 接口使用[统一的 JSON 对象解码](../../prototypes/contracts/src/json_input.rs)。同一对象内的键解开转义后必须唯一，包括数组嵌套的对象。不同对象可使用相同的键。重名在执行前报错。

`pavo` 的 `--params`、磁盘会话、进程运行器、HTTP、C 接口和知识账本对[原始 JSON 整数](../../crates/pavodb/src/json_input.rs)做额外检查。没有小数点和指数的数字必须在 `-9223372036854775808` 到 `18446744073709551615` 之间，超界会在分派前报输入错误，避免相邻整数被舍入为同一个 DOUBLE。字符串保持原样，显式小数、指数和 `-0` 按浮点数解码，整数零应写 `0`。各字段仍有自己的类型限制，例如运行器允许 `u64` 请求编号，但普通 Cypher 整数参数只允许 `i64`。

普通 Cypher 查询的列表和映射参数也遵循 INT64 范围。对绑定时使用的容器，每个元素或字段消耗一步，嵌套值从深度 0 起最多到 128。同名参数重复引用只检查一次，每次执行重新绑定。超出范围的整数在读取行或写入前返回 `bind`。调用方须保留整数类型，已在宿主端转成 DOUBLE 的数值无法恢复原始精度。Python 和 TypeScript 客户端发送前还会检查未引用的参数。`1e30` 在 Python 中可作为有限浮点数传入，在 TypeScript 中会因 `Number.isInteger` 为真且超出安全整数范围而被拒绝。见[参数边界回归](../../crates/pavodb/tests/parameter_domain.rs)。

缺参数默认在绑定时报错。仅为验证或适配旧查询，事务外调用 `session.set_missing_parameters_as_null(true)?`。此选项在执行时生效，含已准备语句和写入。在查询、过滤、赋值等每个独立表达式中，只要含未提供的参数，整个表达式在绑定前替换成 NULL。显式传入 NULL 则按普通表达式求值。示例 `RETURN $x IS NULL` 在缺少 x 时得到 NULL，传入 `{"x":null}` 时得到 true。过程仍检查自身必需参数。此行为可能掩盖表达式内其他错误，也可能清空可空属性。勿在未知写入脚本上开启。验证边界见[对照报告](../08-progress/04-m2-integration.md)。

### 1、必填与复合唯一键

```cypher
CREATE NODE TABLE Item(id INT64 PRIMARY KEY, source STRING NOT NULL,
                       code STRING NOT NULL, UNIQUE(source,code));
CALL show_constraints('Item') RETURN *;
```

节点与关系都支持字段级 `NOT NULL` 和表级 `UNIQUE`。每表最多 8 个唯一键，每个键含 1 至 8 个不同字段，支持 `INT64`、`BOOLEAN`、`STRING`。任一字段为空时，该行不参加对应的唯一性比较。主键及必填项在逐行写入时检查，唯一键按提交时的最终状态检查。显式事务内可以交换两行的业务键，提交冲突将整批放弃并释放写者。表内检查包含所有端点的关系。每次提交按键扫描相应表，临时集合随表的行数增长。

内省返回 `constraint` 与 `fields` 两列。表新增约束时 `show_tables` 的注释为 `pavodb:constraints-v1`。目录编码、回退与全检见[持久化说明](../../prototypes/storage/README.md)。[逻辑迁移包 v1](../../tools/migration/README.md)拒绝无法保留约束的导出。

## 四、当前开发版的分析过程

在 Rust 中调用 `session.call("algo.pagerank", options)`。在 Cypher 中用 `CALL algo.pagerank($options) RETURN *`，参数为 `{"options":{"topK":10}}`。不传参数时使用空括号。只接受零个参数或单个对象参数，不将查询字符串拼入选项。过程只读，可在当前写事务中检查未提交的状态。工作预算由 `run_with_budget` 传入。

- `pavo.procedures` 列出本构建的命名空间过程，`pavo.stats` 返回节点、边、表数量和目录版本，`pavo.tables` 还列出主键、实际行数及端点。禁用默认特性仍可使用这三个过程。
- 可通过 `build_search_index`、`open_search_index` 和 `search_index` 在 Rust 中使用[独立全文与向量索引](../04-modules/07-indexed-search.md)，仅限已提交的图。
- [分析过程](../04-modules/01-overview.md) 使用当前快照，按物理 ID 稳定编号。通用选项 `nodeLabels` 和 `edgeLabels` 为表名数组。省略时包含全部，空数组选择零项。只保留两端均入选的边。未知表、错误类别和未知选项均拒绝。
- 默认 `directed:true`，无向投影对普通边补反向弧，自环只保留一次，平行边仍分开。不同算法对无向化、重边、权重另有限制，以模块页为准。指定 `weight` 时入选关系都必须具备这个非负有限数值字段。未指定按 1 计。
- `source` 和 `target` 可传物理 ID 或 `{"label":"Paper","key":3}`。推荐业务键，跨文件迁移需重新定位物理身份。PageRank 的 `seeds` 为 ID 列表。
- `asOf` 取 INT64，按应用约定的同一单位检查节点和边的 `validFrom <= asOf < validTo`。空值或未声明的一侧视为无界，非法区间拒绝。只过滤当前数据，不能读取已删除记录。计算成本包括构造图投影和算法本身。预算为估算值，不能代替进程内存上限。

## 五、属性更新与文件复制

支持 `SET n.name = $name`、`REMOVE n.name` 和 `MERGE ... ON CREATE SET ... ON MATCH SET ...`。字段须已声明，主键不可更新。删除可空属性使字段回到 NULL。与建图一样，显式事务出错后回滚。

`MERGE` 模式中的 `DOUBLE` 属性可精确匹配整数。创建时，模式里显式提供的 NULL 或无法精确写入 `DOUBLE` 的整数会触发 `constraint`。建议将可空值放在 `SET` 中，仅把能稳定匹配的字段放进模式。使用 `UNWIND` 批量连边时，读取标量或列表的映射字段会使整句失败。详见[执行规则](../../prototypes/execution/README.md)。

批量写入可把 `rows` 传成 `[{"id":7,"props":{"name":"Pavo"}}]`，每一行把主键和待写字段分开。以下语句假定 `V` 已声明主键 `id` 和可空列 `name STRING`。

```cypher
UNWIND $rows AS row
MERGE (n:V {id:row.id})
ON CREATE SET n += row.props
ON MATCH SET n += row.props
RETURN n.id, n.name
```

节点和关系都可用 `SET n += $props`。`SET n = {name:'Pavo'}` 也只更新列出的字段，省略列保留原值。迁移依赖整图属性替换的查询时，须显式列出要清空的字段。`SET n = $props`、修改主键、写入保留字段或未声明列会失败。详见[更新规则](../../prototypes/execution/README.md)。

`Database::open_read_only(path)` 使用文件只读模式，不创建缺失文件，不修复不干净的库。调用 `db.copy_to(new_directory)` 将最近已提交的快照写入全新私有目录中的 `candidate.tmp`。关闭重开后核对图内容、身份和基本索引，再用硬链接排他创建 `graph.pavo`。目标卷需支持硬链接。写入、复核或链接失败时保留原件，换新目录重试。不得使用未验收目录或临时文件。v1 文件通过此方式写出 v2 格式。见[复制回归](../../crates/pavodb/tests/copy.rs)及[发布中断测试](../../crates/pavodb/src/migration/crash.rs)。

### 1、显式文件容量

`StoreOptions::new(bytes)` 控制单个句柄允许的 v2 表定义、节点与关系 JSON 总字节。默认 256 MiB，最小 1 字节。64 位平台最大 4 GiB，32 位最大 256 MiB。单条仍限制 8 MiB。`Database::{open_with_options, create_new_with_options, open_existing_with_options, open_read_only_with_options}` 接受路径和选项。`db.options()` 读取配置，`copy_to` 将其用于目标的写入和重开验证。

容量不写入文件，超过默认值的库每次打开均须显式指定足够的额度。v1 按原 64 MiB 只读约定。内存图不受磁盘容量限制。提高容量前应给全部记录、索引、写快照和查询分配预留内存。C ABI v1 当前使用默认容量。

### 2、只读按需访问

[RecordReader](../../prototypes/storage/src/reader.rs) 用于已关闭的 v2 文件。打开时读取表定义、元数据和可用的[磁盘索引](../../prototypes/storage/INDEX.md)句柄，不在内存重建全图和邻接。`get` 按物理身份读取，`scan` 从指定身份之后顺序读取，可通过 `take` 提前停止。示例中调用方提供自己的路径。

```rust
use pavodb::{Budget, RecordKind, RecordReader, Result, StoreOptions};

fn inspect(path: &std::path::Path, after: u64) -> Result<()> {
    let options = StoreOptions::new(512 * 1024 * 1024)?;
    let reader = RecordReader::open_with_options(path, options)?;
    let budget = Budget::default();
    println!("{} nodes", reader.info().nodes);
    for row in reader.scan(RecordKind::Node, after, &budget)?.take(100) {
        let node = row?;
        println!("{}", node["_id"]);
    }
    Ok(())
}
```

- 首次传入 `after = 0`。后续从上页末行的 `_id` 继续，节点和关系游标分开。`get(RecordKind::Node, id, &budget)` 在身份不存在时返回 `Ok(None)`。物理身份不能替代业务主键。
- 句柄持有只读文件和固定快照，不能与同一文件的写者同时使用。打开时核对表定义、计数和声明大小，访问时核对实体类型、身份、字段与关系两端。关系可能额外读取两个节点，预算累计计入被解码的记录字节。同一预算在多次调用间共享，首个错误终止该迭代器。
- 用 `reader.verify_indexes(&budget)` 从实体逐键复核主键、出入边和逻辑总字节，未建索引时会报错。对已关闭的 v2 副本可用 `RecordReader::rebuild_indexes(path, options, &budget)` 以单个同步事务重建。详细边界和失败恢复见[索引维护](../../prototypes/storage/INDEX.md)。已输出的部分行不会因后续错误撤回。常规 Cypher 查询、遍历和写事务仍用完整快照。
- `has_indexes()` 报告当前文件能否直接定位。`get_by_primary_key(label, &key, &budget)` 按标签和有类型的主键查找。`adjacent_edges(id, Direction::Out, after, &budget)` 按边身份递增返回，`checked_neighbors` 同时给出对应的另一端节点。`Direction::In` 查看入边，`Direction::Both` 合并两个方向并保留每条平行边，自环只返回一次。旧文件可回退到记录扫描。
- 节点非主键等值索引默认关闭。`RecordReader::replace_property_indexes(path, options, &[("V", "score")], &budget)` 在离线事务中指定完整字段集。通过 `reader.property_indexes()` 查看字段、非空数和不同值数，`reader.seek_property("V", "score", &json!(10), after, &budget)` 按物理身份续读。旧写者提交或按图复制后需重新配置，详见[索引范围及回退](../../prototypes/storage/INDEX.md)。
- [DiskQuery](../../crates/pavodb/DISK_QUERY.md) 用独立只读入口在磁盘上执行有界查询子集。`DiskQuery::open_with_options(path, options)?.execute(query, params, &budget)` 使用同一目录绑定。同句柄的 `explain(query, params, &budget)` 可在读取实体前检查所选物理路径和候选读取量估计。不支持的形状直接报错。需要分批消费时调用 `execute_batches(query, params, &budget, batch_rows, consume)`。回调接收带列名的 `Output`，回调出错或共享预算取消时中止，最终成功前的输出均为暂定。

### 3、模式试迁移和回退

`Database::plan_migration(&[TableChange], probes, &budget)` 固定源库的已提交快照，在内存里试建整图。每个变更给出源表、无 `IF NOT EXISTS` 的完整目标建表语句和目标列来源。默认取同名字段，也可指定 `ColumnSource::Field` 或 `Constant`。仅支持原类型或经字符串精确往返的标量，带前导零的整数文本会拒绝。未修改的关系自动跟随节点改名，显式关系定义写目标端点名。主键可以改变，已有节点号、关系号、平行边、自环和分配水位保留。空表也校验目标定义和列映射。

检查 `impact()` 中的行数、列转换、删除、主键、端点和约束变化。试跑参数化语句只做解析与绑定，`invalid_queries()` 返回需修订语句的零基序号。业务方负责提供所用语句和复核实际结果。候选与原件同时驻留内存，使用默认图预算前先评估数据量。新副本重建并逐键核对主键和双向邻接。

`primary_key_changed` 比较主键名称、类型和来源。仅改表名或显式指定同名同类型的原主键时保持为假。换列、常量替换及同名异型转换均记为变化。见[主键影响回归](../../crates/pavodb/tests/migration_impact.rs)。

`index_impact()` 逐项列出当前生效的属性索引。能唯一对应的支持类型随改名和无损转换重建，升为主键的列由主键索引覆盖。一个源列映射到多个可索引目标时，优先保留仍引用该源列的同名目标。其余歧义、删除或不再可索引的字段标为 `Unmapped`，需确认 `accept_loss` 才能发布。该列表不恢复已被旧写者停用的索引。普通 `copy_to` 仅复制实体图并重建基本索引。

先按[属性索引限制](../../prototypes/storage/INDEX.md)排除表名或列名超过 1024 个 UTF-8 字节的普通字段，再看剩余目标是否唯一。主键索引独立于该限制。[迁移索引回归](../../crates/pavodb/tests/migration_indexes.rs)同时复核长度边界、改名后的查询、双向关系及回滚。

`plan.publish_copy(&db, new_dir, accept_loss, &budget)` 在受信任的本地卷创建独立目录。源快照过期、另一写者活动、探针失败、删除列或丢弃属性索引未获明确接受、超限时不发布。成功前先同步写入临时文件，重开比对完整图，再以硬链接排他创建 `graph.pavo`。文件系统需支持硬链接。中途失败的目录和 `candidate.tmp` 不可用作已验副本。原库始终保留，切换前停止业务写入，核对最终快照后再让应用选用新路径。未向新库写入时可直接选回原库。切换后的新增写入需另行回放。

试迁移按工作量和预计物化字节计费，包含空表目录、列映射与常量、记录转换、唯一性扫描和嵌套查询参数。探针的联合分支共享调用预算。超限或取消直接返回 `budget` 或 `cancelled`，不会列入 `invalid_queries()`。发布可以传入新预算，也可以复用试迁移的剩余额度。创建目录前会先对重开所需的候选目录和记录计费，后续索引重建与逐键核对继续扣减。预检失败不会创建目录，暂存阶段失败不会发布 `graph.pavo`。预算是工作量与内存用量的估算，文件容量和进程峰值内存需另行核对。见[预算与发布回归](../../crates/pavodb/tests/migration_budget.rs)。

用 `cargo test --locked -p pavodb --lib migration::crash` 在子进程发布前和发布后直接退出。前者只允许残留临时候选。后者可能同时存在两个硬链接，先按 `graph.pavo` 只读复核新模式与索引，勿编辑同一文件的临时别名。该回归模拟进程退出，掉电后的目录项持久性取决于文件系统。

## 六、批量写入与逻辑计划

- [批量 API 与示例](../../crates/pavodb/src/bulk.rs)接收 `session.bulk_insert(nodes, edges, &budget)`，直接处理迭代器，先写 `BulkNode` 再写 `BulkEdge`。边用 `(表名, 主键值)` 指定两端，保留整数或字符串类型。目标表需要提前声明。重复主键、端点缺失、约束或预算错误回滚整批。`try_bulk_insert` 可接收有失败返回值的行解码器。迭代器工作期间占用单写者，取消点在行之间。大输入按事务规模选择分批策略。
- 返回的 `BulkIds.nodes` 和 `BulkIds.edges` 分别保持输入顺序。自动提交模式成功即已提交，显式事务中身份在提交前临时有效，失败后应回滚。Cypher 中以 `MATCH` 找端点再 `CREATE` 的语句会跳过没有匹配的行，直接批量接口要求每行都可写。
- `session.explain(&prepared, params)` 按当前事务视图或已提交快照绑定。返回列 `branch, operator, detail`。普通语句及联合结果使用分支 0，联合子句从 1 编号。可解释 DDL 和写语句，不执行表达式、过程或更新。解释失败不改变事务状态。解析和绑定仍会拒绝无效输入，过程仅核验注册与参数外形，执行期选项及约束仍以实际调用为准。
- 计划显示逻辑算子，包括 `PrimaryKeySeek`、`PrimaryKeyLink`、`NodeCount`、`EdgeCount`、`NodeProjection` 和 `TopK`。单跳可用 `EndpointPrimaryKeySeek` 或 `EndpointIdentitySeek` 从右端定位。简单单节点过滤可出现 `FilteredNodeCount`、`FilteredNonNullCount`、`FilteredNodeProjection`，见[执行策略](../../prototypes/execution/README.md)。一般 `Match` 仍可在执行中按前序绑定或小集合选择索引。计划不含成本估计、运行计时或参数值。该接口通过 [CLI](../11-hosts/00-overview.md) 的 `:explain` 和 [HTTP](../11-hosts/01-http.md) 的 `/v1/explain` 提供，未扩展 Cypher 文法中的 `EXPLAIN` 语句。
- 非 Rust 宿主也可在同一进程使用 [C ABI v1](../../crates/pavodb-ffi/README.md)，或通过 [JSONL](../../prototypes/runner/README.md) 使用独立进程。入口的自动提交、凭据和结果上限按各接口约定。
