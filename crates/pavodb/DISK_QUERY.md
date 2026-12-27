# v2 磁盘只读 Cypher 子集

> **对应代码** — [Rust 入口](src/disk_query.rs) · [节点执行器](../../prototypes/execution/src/scan/stream.rs) · [回归](tests/disk_query.rs) · [命令行](../../docs/11-hosts/00-overview.md)
> **维护提示** — 扩展磁盘算子时同步差分样本、可接受的语句形状和预算口径
> **最后验证** — 2026-12-27

## 一、打开和查询

开发预览版 `pavodb::DiskQuery` 显式打开已关闭的 v2 文件。它持有只读句柄，复用同一快照的目录、绑定规则和记录校验。语句使用参数绑定，缺失参数报错。完成后释放句柄才能重新打开写者。

启用 [`temporal`](../../prototypes/execution/TEMPORAL.md) 后，`explain`、`execute`、`execute_batches`、`profile` 和 `profile_batches` 每次调用各自开始一条语句。该次调用的事务时刻与语句时刻一致，编译计划、分页求值和执行共用同一次采样。重复传入同一个预算会保留累计用量和取消状态，不继承上次调用的时刻。

```rust
use pavodb::{Budget, Database, DiskQuery, Params, Result, json};
use std::path::Path;

fn inspect(path: &Path) -> Result<()> {
    {
        let mut session = Database::create_new(path)?.session();
        session.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY, title STRING)", Params::new())?;
        session.execute("CREATE (:V {id:1, title:'星图'})", Params::new())?;
    }
    let reader = DiskQuery::open(path)?;
    let page = reader.execute(
        "MATCH (n:V) WHERE n.id = $key RETURN n.title AS title LIMIT 1",
        Params::from_iter([("key".into(), json!(1))]),
        &Budget::default(),
    )?;
    assert_eq!(page.rows[0][0], "星图");
    Ok(())
}
```

`DiskQuery::open_with_options(path, options)` 接受与 [RecordReader](../../prototypes/storage/README.md) 相同的 `StoreOptions`。路径不存在、写锁冲突、格式不符或超出文件逻辑容量均拒绝打开。目录和行数在打开时校验，实体在访问时逐条校验。需要验证全部行、主键唯一性和邻接时，请用 `Database::open_read_only_with_options` 完整打开。离线核对磁盘索引使用 [verify_indexes](../../prototypes/storage/INDEX.md)。

### 1、查看当前快照的访问计划

调用 `reader.explain(query, params, &budget)` 或在 CLI 的 `--disk-query` 参数后附加 `--explain`。与执行共享解析、绑定、形状检查、查询参数、分页边界和访问选择，不读取实体。返回 `operator`、`detail`、`estimatedReads` 三列，不返回绑定的参数值。最后一列仅指访问算子的候选读取数估计。全表路径按总记录数估计，每个有索引的主键按一次估计，其余无法估计的算子填 NULL。没有匹配到主键或提前完成分页时，实际读取数可能更低。

单节点优先主键，其次选择已显式维护的[属性等值索引](../../prototypes/storage/INDEX.md)。只接受明确标签和同类型的非空等值条件。模式属性与安全的最左侧 `WHERE` 等式可作为候选。多个可用属性按非空数除以不同值数向上取整，优先选较小者，同值时按字段名选。零值列估计为零。分布不均会影响估计，仍按实际键定位、逐条校验完整过滤条件和重数。范围、混合浮点比较、仅含 `OR` 的过滤及未维护属性等情况按记录扫描。

例如 `MATCH (n:V) WHERE n.title=$title RETURN n.id` 在配置标题索引后首步为 `PropertySeek`。无该索引时为 `NodeScan`。可定位的主键与邻接分别为 `PrimaryKeySeek` 和 `AdjacencySeek`，旧文件需扫描时为 `PrimaryKeyScan` 和 `EdgeScan`。分页上限为零时显示 `Empty`。该选择只在已显式打开的磁盘只读入口生效。

### 2、在点写期间查询固定快照

[按需写者](../../prototypes/storage/TRANSACTIONS.md)独占文件时，使用 `DiskQuery::from_snapshot(&snapshot)` 借用一次 `PointWriter::snapshot()` 得到的已发布视图。返回的 `SnapshotQuery` 不再打开文件、不重新审计索引，也不申请写者名额。它与独立打开的 `DiskQuery` 共用 `explain`、`execute` 和 `execute_batches` 的查询范围、计划选择和资源限制。只能读取该次快照，不能执行写语句。

下面假定已有表 `V(id INT64 PRIMARY KEY, score INT64)` 及两条记录，主键 2、3 的分值分别为 20、30。调用方已按点写条件打开索引有效的 v2 文件。

```rust
use pavodb::{Budget, DiskQuery, Params, PointWriter, Result, json};

fn compare(writer: &PointWriter) -> Result<()> {
    let before = writer.snapshot()?;
    let old = DiskQuery::from_snapshot(&before);
    writer.set_i64_batch(
        "V", "score", &[(json!(2), 21), (json!(3), 31)], &Budget::default(),
    )?;
    let after = writer.snapshot()?;
    let new = DiskQuery::from_snapshot(&after);
    let q = "MATCH (v:V {id:2}) RETURN v.score AS score";
    assert_eq!(old.execute(q, Params::new(), &Budget::default())?.rows[0][0], 20);
    assert_eq!(new.execute(q, Params::new(), &Budget::default())?.rows[0][0], 21);
    Ok(())
}
```

已有视图不会随提交刷新。[并发回归](tests/snapshot_query.rs)在第一批输出后另起线程提交，验证剩余批次仍读取旧值，新快照只见完整提交。快照借用写者，查询视图借用快照。长时间保留旧快照会推迟磁盘页回收，完成读取后应及时释放。

### 3、重复使用语法树

开发预览版默认每次解析。在一个会话中反复点查时，可创建 [`DiskStatementCache`](src/disk_query/cache.rs)，通过 `disk.with_cache(&cache)` 或 `DiskQuery::from_snapshot(&snapshot).with_cache(&cache)` 取得视图。执行、解释和统计可共用缓存。下面假定已存在 `V(id INT64 PRIMARY KEY, score INT64)`。

```rust
use pavodb::{Budget, DiskQuery, DiskStatementCache, Params, Result, json};

fn scores(disk: &DiskQuery) -> Result<()> {
    let cache = DiskStatementCache::default();
    let view = disk.with_cache(&cache);
    for id in [1, 2] {
        let params = Params::from_iter([("id".into(), json!(id))]);
        view.execute("MATCH (n:V {id:$id}) RETURN n.score", params, &Budget::default())?;
    }
    assert_eq!(cache.stats().hits, 1);
    Ok(())
}
```

- 完整的原始文本是键，空格和注释也参与比较。文本中的字面量会保留到淘汰或缓存释放，业务值应通过参数传入。只存首次成功调用的未绑定语法。每次重新检查目录、参数、语句时点、预算和取消，重新选择访问计划。缓存不持有快照、参数值或输出。
- 默认最多 16 项、1 MiB。可用 `DiskStatementCache::new(条目上限, 字节上限)` 分别限定，任一为零时不接纳条目。按最近最少使用顺序淘汰。若单条过大或含未支持计量的表达式，则正常执行并跳过存储，不挤走其他条目。
- `stats().bytes` 计入有效槽、原文、共享语法树和其中字符串、向量的容量及表达式分配。未计入分配器开销、队列空槽、并行调用仍持有的引用和执行临时内存。该限制独立于 `Budget`，也不能代替进程内存限制。缓存锁只保护查找、更新和统计，调用方可以在批次回调里再次查询。
- [并发回归](tests/snapshot_query.rs)让旧快照的回调暂停，另一线程提交写入、取消旧请求，再用独立预算查询新快照并淘汰正在使用的语法。取消只影响共享该预算的调用。重新查询仍按各自快照返回提交前或提交后的完整值。

## 二、语句范围

只接收一个常规 `MATCH`，用单节点或下节规定的有向一至两跳模式，可带标签、模式属性和可选 `WHERE`，后接一个 `RETURN`。直接使用与常规会话相同的解析器和绑定器。以下示例可在上一节的示例库执行。

| 形状 | 示例 |
|---|---|
| 主键定位 | `MATCH (n:V {id:1}) RETURN n.id,n.title` |
| 三值逻辑、字符串过滤、计数 | `MATCH (n:V) WHERE n.title IS NULL OR n.title STARTS WITH '星' RETURN count(n)` |
| 非空计数 | `MATCH (n:V) RETURN count(n.title)` |
| 全部节点计数 | `MATCH (n) RETURN count(*)` |
| 直接投影、分页 | `MATCH (n:V) RETURN n AS item, n.id AS key SKIP 0 LIMIT 1` |
| 有界排序 | `MATCH (n:V) RETURN n.id AS k ORDER BY n.title DESC,k LIMIT 5` |

- 过滤支持属性与标量字面量、参数或属性之间的比较，空值判断、逻辑组合，以及显式标签下的布尔属性和字符串前缀、后缀、包含判断。主键模式属性和可安全提前求值的主键等式会使用记录读取器定位。浮点比较保留数值语义，不能用精确整数主键替代。缺失有效索引的旧快照按记录扫描。所有候选仍校验标签、模式属性和过滤条件。
- 节点、关系与中间节点的 `DOUBLE` 模式属性可用整数精确匹配。例如 `{cost:1}` 命中 `1.0`，`{cost:9007199254740993}` 不会命中 `9007199254740992.0`。可用其他字段的索引筛选候选，再复核数值。见[常驻与磁盘对照](tests/numeric_patterns.rs)。
- 直接投影支持节点、属性、别名和绑定展开的通配符。无排序时按内部身份递增扫描，取得足够的匹配行后立即停止。有排序时必须提供 `LIMIT`，排序键仅支持直接属性或投影属性的别名。等值行保留输入顺序。筛选期间候选行数按 `SKIP + LIMIT` 的两倍限制，仍需检查全部候选。
- 计数仅支持单个 `count(*)`、`count(n)` 或 `count(n.field)`，不带排序或分页。无匹配记录也返回一行零。
- 写语句返回 `transaction`。已成功绑定但超出范围的查询返回 `unsupported`，包括三跳及以上遍历、`OPTIONAL MATCH`、`WITH`、`DISTINCT`、其他聚合、任意算术投影和 `UNION`。不会自动切换成完整图加载。普通 `Database` 会话的执行方式不变。

## 三、左端主键定位的有向一至两跳

先按左端节点的明确标签和主键定位，再按各跳的方向读取经校验的关系与邻居。左端模式只允许提供该主键，值须为字面量或参数。关系、中间节点和右端模式可指定标签，也可用字面量或参数限定属性。以下例子假设关系表 `E` 具有 `FROM V TO V` 和 `w INT64` 定义。

```cypher
MATCH (a:V {id:$id})-[r:E {w:2}]->(b:V)
WHERE b.title IS NOT NULL
RETURN b.id AS id, b.title AS title ORDER BY id LIMIT 10
```

```cypher
MATCH (a:V {id:$id})<-[:E]-(b:V) RETURN count(*)
```

```cypher
MATCH (:V {id:$id})-[:E]->(:V {title:$title})<-[:E {w:2}]-(c:V)
RETURN c.id LIMIT 100
```

- `WHERE` 和 `RETURN` 只接受上节支持的右端节点表达式，排序可以引用投影别名。不会将右端主键过滤转换成只返回一条邻居记录的查找。无排序时结果遵循关系内部身份顺序。平行边分别计数，有向自环在单个方向只贡献一行。
- 两跳按每条首跳关系依次展开第二跳，同时最多持有两个邻接游标。相同节点可由多条路径抵达，也可沿反向关系回到起点。按路径逐行返回并累计计费，无排序投影达到 `LIMIT` 时立即停止。排序或计数仍可能耗尽预算。
- 拒绝无向关系、命名路径、变长、重复的模式变量、左端无主键、动态模式属性及引用左端、中间节点或关系变量的投影和过滤。旧文件缺少有效索引时，定位起点和逐跳读取关系可能都需扫描。

## 四、资源约束

磁盘查询及解释计划与常驻查询共享[参数绑定规则](../../prototypes/binder/README.md)。绑定时对实际使用的列表元素和映射字段各计一步，嵌套整数超出 INT64 时在开始扫描前拒绝。

`Budget` 在记录读取、谓词、分页和结果之间共享，默认 200 万步、128 MiB 累计字节。已读取的原始记录即使被跳过或过滤也计费，投影值、排序额外键与索引查找也会消耗预算。处理较大的文件可按负载使用 `Budget::new(2_000_000, 512 * 1024 * 1024)`。文件容量限制、查询预算、进程峰值内存三者独立。取消或预算耗尽会整体返回错误，可换新预算继续使用原句柄。

输入按需解码。`execute` 在内存中汇集最终 `Output`，适合较小结果。连续导出可以通过 `RecordReader::scan` 按内部身份续读，反复增大 `SKIP` 会重复扫描前缀。

### 1、批次消费和取消

需要投影或过滤时可在同一查询中按批消费。下例以 256 行为上限，仅在整条查询成功后返回总行数。

```rust
use pavodb::{Budget, DiskQuery, Params, Result};

fn consume(reader: &DiskQuery, budget: &Budget) -> Result<usize> {
    let mut count = 0;
    reader.execute_batches(
        "MATCH (v:V) RETURN v.id",
        Params::new(), budget, 256,
        |batch| {
            count += batch.rows.len();
            Ok(())
        },
    )?;
    Ok(count)
}
```

批量上限必须为正数，按实际行分配。每批 `Output` 带相同的列名，重复列头另计累计字节。空集也回调一次，返回列名与空行数组。无排序投影在凑齐一批时立即回调，未完成本批消费前不读取下一行。排序先按有界窗口取出整页，计数先处理完全部候选。回调同步运行，等待外部输出的耗时由调用方控制。

用共享预算的 `cancel()` 请求取消，或让回调直接返回错误。每批交付前后均检查取消。回调失败后不会请求下一批。取消、超限和读取失败均可发生在已输出部分行之后，须检查最终返回值并丢弃不完整结果。预算、快照和语句在批次之间不重置。

```bash
cargo test --locked -p pavodb --test disk_query --test disk_plans --test disk_batches --test filtered_scans --test snapshot_query --test numeric_patterns
```

## 五、只读执行统计

开发预览版增加实验入口 `DiskQuery::profile` 和 `profile_batches`。借用读取器或固定快照得到的 `SnapshotQuery` 提供相同方法。[执行统计](src/disk_query/profile.rs)与结果共用一次绑定和一次执行。仅需看计划时继续用 `explain`。既有执行入口不采集读数或逐行时间。

```rust
use pavodb::{Budget, DiskProfile, DiskQuery, Output, Params, Result};

fn measured(reader: &DiskQuery) -> Result<Output> {
    let mut report = DiskProfile::default();
    let result = reader.profile(
        "MATCH (v:V {id:1}) RETURN v.id",
        Params::new(), &Budget::default(), &mut report,
    );
    eprintln!("{}", report.to_json());
    result
}
```

`profile_batches` 在预算参数后依次接收批大小、`&mut DiskProfile` 和消费回调。每次调用重置统计，保留计时选择。只有返回 `Ok` 且 `complete` 为真时才可使用完整结果。取消、绑定失败、超限或回调报错均保留原错误阶段和不完整统计。执行前失败可能没有算子。

| JSON 字段 | 计量口径 |
|---|---|
| `operators` | 依次列出与 `explain` 一致的 `operator`、`detail`、`estimatedReads`。估计为单次访问的候选读取量，未知为 `null` |
| `calls`、`actualReads` | `calls` 统计进入该层访问的次数，含在读取前因超限、取消或键类型而停止的调用。`actualReads` 累计探测的主键、遍历的属性或邻接项、扫描的实体数。已建索引时，有效主键探测未命中记一次，属性或邻接范围为空记零次。不可能命中的错误类型可提前返回。例如[统计样例](examples/profile_sessions.rs)的单步预算在主键定位前耗尽，首个算子 `calls=1`、`actualReads=0`。`Empty` 两项均为零 |
| `nodeRecords`、`edgeRecords` | 成功解码的节点、边记录。含端点核对和重复解码。端点复用时不重复计数。非访问算子的四项访问统计均为 `null` |
| `matchedRows` | 到达末端且通过模式和过滤的行数，在跳过、取页、聚合和 `count(字段)` 排空值之前。无序 `LIMIT` 可能提前停止 |
| `rows`、`batches` | 已交给消费回调的行数和批数，含消费失败的最后一批。成功的空结果为零行一批 |
| `steps`、`bytes` | 本次执行成功扣除的工作步数与累计计费字节，包括绑定与重复列头。外层使用同一预算的其他请求不计入 |
| `timing` | 默认 `null`。用 `DiskProfile::with_timing()` 额外采集纳秒计时 |

`firstRowNs`、`lastRowNs` 是从本次解析前至产出首行、末行的时间，没有产出时为 `null`。排序须等待排序窗口完成。产出不代表已经凑齐一批或被接收。`elapsedNs` 含执行与同步回调，`consumerNs` 是其中回调的累计耗时。两者均不含打开文件、最终报告编码或回调以外的消费。计时和计数均有开销，`bytes` 不代表进程内存。访问统计不包含磁盘页、操作系统缓存或文件读取字节。

[命令行](../../docs/11-hosts/00-overview.md)和[本地会话](../../docs/11-hosts/03-disk-session.md)输出相同的 `profile`。报告省略参数值和查询文本，但算子详情可能包含表名和字段名。公开前应复查。用[逐项回归](tests/disk_profile.rs)对照估计、实耗、精确预算和失败边界。
