# 宿主与工具

> **对应代码** — `crates/pavodb/src/bin/pavo.rs`、`prototypes/runner`、`crates/pavodb-server` 与 `prototypes/hosts`
> **维护提示** — 新增宿主、分发形式或 AtlasGraph 对接行为时更新
> **最后验证** — 2026-12-27

## 一、桌面与开发工具

- Rust 库是默认入口。[会话](../10-developer-api/00-overview.md) 在宿主进程内执行，不监听网络。同步 API 可能阻塞，异步应用应交给合适的工作线程。
- [Bolt 协议子集](02-bolt.md)单列协议、类型和权限范围，驱动验证按版本分别登记。
- [C ABI](../../crates/pavodb-ffi/README.md) 适用于支持 C 调用约定的宿主。[独立 HTTP 服务](01-http.md)适用于共享一个数据库文件的多客户端，默认只读，需要单独启动。两者均可独立关闭默认分析特性。
- [按需磁盘会话](03-disk-session.md)通过 `pavo --disk-session` 提供本地 JSONL、快照读取和可选受限点写。
- `pavo [路径]` 默认内存库。管道输入保持每行一条语句和 JSON 输出。可用[文章图脚本](../../examples/knowledge.cypher)起步。
- [MCP](../../tools/mcp/README.md) 用于本机 Agent 只读访问副本。服务不启动 HTTP。使用 [Python](../../tools/python/README.md)、[TypeScript](../../tools/typescript/README.md) 或 [RDF 工具](../../tools/rdf/README.md) 时，应显式选择可写工作库和只读副本。
- [pavo-runner](../../prototypes/runner/README.md) 在可信本地进程间使用 JSONL，支持参数、句柄、事务及结果分页。不要直接开放给网络。文件路径由调用者选择。

### 1、独立命令行

从仓库根目录运行 `cargo build --locked -p pavodb`。以下示例在独立目录建库并只读查询。

```bash
dir=$(mktemp -d)
target/debug/pavo --create --script --atomic "$dir/demo.pavo" <<'CYPHER'
CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64);
UNWIND [1,2,3] AS i
CREATE (:V {id:i,score:i*10});
CYPHER
target/debug/pavo --read-only "$dir/demo.pavo" --params '{"k":2}' \
  -c 'MATCH (v:V {id:$k}) RETURN v.id,v.score' --format csv
target/debug/pavo --read-only "$dir/demo.pavo" --format table \
  -c ':explain MATCH (v:V) RETURN v.score ORDER BY v.score DESC LIMIT 1'
```

- 指定文件路径时默认打开或创建。用 `--create` 排他新建，目标已存在即失败。用 `--existing` 只打开已有库，避免拼写错误导致建空库。`--read-only` 只读打开已有文件，不修复或创建。`--create` 与后两项互斥。这三个选项均要求文件路径。旧版 v1 文件始终只读。
- `--max-graph-bytes N` 设置本次打开和提交时允许的 v2 逻辑值总字节数。N 使用十进制整数，不带单位。默认 268435456（256 MiB），最小 1，64 位构建最高 4294967296（4 GiB），32 位构建最高 268435456。计入表定义、节点与关系序列化后的值，磁盘文件大小和进程内存另计。单条记录仍限 8 MiB。配置不写入文件，增大后应给所有重开进程配置足够的限额。常规会话仍会加载全部图和索引，调高前先核对可用内存。
- 该参数要求文件路径，内存库或重复设置会报错。v2 超限时拒绝打开或提交，保留已提交的内容。旧版 v1 仍按原有限制读取。复制示例为 `pavo --max-graph-bytes 536870912 --copy SOURCE NEW_DIRECTORY`，源库的 v2 读取、目标 v2 写入和只读复核均使用相同限额。目标目录必须不存在，所在卷需支持硬链接。程序在临时文件通过重开和基本索引检查后才发布 `graph.pavo`。失败或中断时按[恢复手册](../05-maintenance/02-recovery.md)复核。复制模式也可搭配下述整库打开限制。
- `--max-open-records N` 在整库打开 v2 文件前限制节点数与边数之和，默认不限。0 仅接受空图。超限返回 `budget`，不解码实体。旧版 v1 不能预查记录数，指定此参数时拒绝打开。该限制允许已打开的写者继续增加记录，重开时需要重新评估。按需查询、记录扫描和索引命令不接受此参数。它不能替代操作系统的进程内存上限。
- `-c/--execute` 和管道逐行模式每次只接受一条语句，可带末尾分号。多条语句会在执行首条前拒绝。逐行模式以 LF 分隔输入记录，记录内的 CR 也能终止 `//` 注释。
- `-f/--file PATH` 和 `--script` 分别从文件及标准输入读取 UTF-8 分号脚本，最后一个分号可省略。交互终端支持跨行语句，以分号结束。单行和单条各限 1 MiB。`--params` 或 `--params-file` 提供至多 4 MiB 的 JSON 参数对象，在同一次调用中复用。各层对象的键解码后必须唯一，重名会在打开数据库前被拒绝。敏感值使用受保护的文件。
- `--format json|csv|table` 控制输出。交互默认表格，表格截断长值。CSV 每个有列结果都有表头，NULL 留空，空串为双引号，复合值为 JSON。CSV 保留原始数据，不处理电子表格公式。
- 独占一行的命令有 `:tables`、`:stats`、`:schema V`、`:procedures`、`:explain QUERY`、`:begin`、`:begin read`、`:commit`、`:rollback` 和 `:help`。普通交互可用 `:quit`。文件复制使用独立入口 `pavo --copy SOURCE NEW_DIRECTORY`。
- `--atomic` 让整段输入共享事务，不能与手工事务命令混合，输出在成功退出前为暂定。脚本首错或事务未关闭时退出失败，回滚未提交内容。未加 `--atomic` 时先前提交仍保留。新文件在执行脚本前已创建，失败回滚不会删除文件。

### 2、按需查看 v2 文件

以下命令用于检查已关闭的文件。只读打开，校验目录和计数，逐行输出所访问的 JSON 记录。普通 Cypher 会话、事务和内存库不使用这条入口。

```bash
pavo --records info graph.pavo
pavo --records nodes graph.pavo --limit 100
pavo --records nodes graph.pavo --after 136 --limit 100
pavo --records edges graph.pavo --max-graph-bytes 536870912
```

`info` 输出中的布尔值 `hasIndexes` 表示当前快照能否使用持久化索引。该标记不保证任意查询都会使用索引。`propertyIndexes` 列出可用的节点属性等值索引，包含表名 `table`、属性 `field`、非空记录数 `nonNull` 和不同值数 `distinct`。

`--after` 是上一页最后一条记录的内部 `_id`，不含该值。节点与关系分别续读。身份可能不连续，不要用行数推算下一页。翻页间应保持同一份离线副本不变。失败时可能已写出部分行，须检查退出码并丢弃不完整导出。完整性边界与 Rust 示例见 [RecordReader](../10-developer-api/00-overview.md)。

### 3、按需执行单条 Cypher

使用 `--disk-query` 对已关闭的 v2 文件执行一条只读查询。沿用第一节的样例库。

```bash
target/debug/pavo --disk-query "$dir/demo.pavo" -c 'MATCH (v:V) RETURN count(*) AS total'
target/debug/pavo --disk-query "$dir/demo.pavo" --explain -c 'MATCH (v:V) WHERE v.score=20 RETURN v.id'
target/debug/pavo --disk-query "$dir/demo.pavo" --batch-rows 2 -c 'MATCH (v:V) RETURN v.id'
target/debug/pavo --disk-query "$dir/demo.pavo" --params '{"k":2}' --format csv \
  -c 'MATCH (v:V) WHERE v.id = $k RETURN v.score AS score LIMIT 1'
```

- 支持节点匹配、从左端主键出发的有向一至两跳、属性投影、过滤和计数等受限形式，精确范围见 [DiskQuery](../../crates/pavodb/DISK_QUERY.md)。不支持的查询会报错退出，不会切到常规会话加载整库。按需校验所读记录，完整检查仍用常规只读打开。
- 必须提供路径及 `-c/--execute`。可附加 `--params` 或 `--params-file`、`--format`、`--max-graph-bytes`，也可显式附加 `--read-only` 与 `--existing`。不接受写操作、冒号命令、脚本、标准输入、`--create`、`--atomic` 或 `--copy`。
- `--explain` 输出当前快照的访问算子和候选读取量估计，不访问实体。计划和执行均会拒绝未支持的语句。图中存在属性索引时，精确类型的等值条件可使用 `PropertySeek`，详见 [DiskQuery](../../crates/pavodb/DISK_QUERY.md)。
- 默认预算为 200 万步、128 MiB 累计计费字节。此模式可单独使用 `--query-steps N` 和 `--query-bytes N` 将工作步数和字节预算设为正整数。例如在 64 位机器上对 260 MiB 数据全表计数，可同时指定 `--max-graph-bytes 274726912 --query-bytes 536870912`。前者限制文件逻辑大小，后者包含扫描已解码记录与结果的累计开销。两项均无法直接限定进程驻留内存。
- 默认在内存中汇集结果。`--batch-rows N` 仅支持 JSON，和 `--explain` 互斥。每行一个带 `columns` 与 `rows` 的对象，最多 N 行记录，N 为正整数。空集也输出一批。成功时最后一行提供 `complete: true`、`batchCount` 和 `rowCount`。退出码非零或缺少完成记录时丢弃所有批次。计费覆盖整次查询。按物理身份续读原始记录另用 `--records`。

使用 `--profile` 在同一次只读执行中收集[计划与实耗](../../crates/pavodb/DISK_QUERY.md)。仅支持 JSON，与 `--explain` 互斥。`--timing` 额外计时，必须与 `--profile` 一起使用。单次输出增加 `openNs` 和 `profile`，分页时二者仅出现在最后的完成记录。这里的 `openNs` 只含打开按需读取器的时间，单条命令不会自动审计整库。查询执行失败时非零退出，标准错误中的 `pavo: ` 后附带 `code`、`message`、`openNs` 和不完整的 `profile`。参数、开库和传输错误可能没有统计。

```bash
target/debug/pavo --disk-query "$dir/demo.pavo" --profile --timing --batch-rows 2 \
  -c 'MATCH (v:V) RETURN v.id AS id'
```

### 4、离线验证和重建磁盘索引

只对已关闭的 v2 文件进行操作。维护前保留已关闭的一致备份，在副本演练。用下列命令逐键核对主键、出边和入边，并在索引缺失或陈旧时从实体重新建立。

```bash
pavo --indexes verify graph.pavo
pavo --indexes rebuild graph.pavo
pavo --indexes verify graph.pavo
```

默认不增加属性索引。在第一节使用的终端中，运行 `target/debug/pavo --indexes rebuild "$dir/demo.pavo" --property V score` 可为示例库的 `V.score` 建立等值索引。建好后，按需会话对 `score` 的点写会返回 `unsupported`。若还要试[点写示例](03-disk-session.md)，请在建索引前保留一份已关闭的独立副本。

每个字段重复一次 `--property 表名 字段名`，该清单替换所有可选索引。未指定清单时保留当前配置。可用 `--clear-properties` 移除全部属性索引，不能同时指定字段。两项均只允许在 `rebuild` 时使用。执行后用 `--records info` 核对字段，用 `--indexes verify` 核对数据与统计。

两种命令均可附加 `--max-graph-bytes N` 和 `--query-bytes N`，前者沿用库容量限制，后者限制维护时累计计费的解码字节，未指定时累计预算为平台 `usize::MAX`。边的端点可能被多次读取，计费可超过文件逻辑大小。`verify` 严格只读。`rebuild` 持有排他锁，只更换派生索引和对应元数据，实体无效时失败。若同步提交时遇到中断，关闭后重开检查，详见[磁盘索引](../../prototypes/storage/INDEX.md)。

在 `verify` 末尾增加 `--profile`，成功时附带 `openAudit`，各阶段的时间和计数见[审计口径](../../prototypes/storage/INDEX.md)。该开关不适用于 `rebuild`。

### 5、只读试导入

`pavo --disk-import-preview DATABASE --source NAME --sequence N --input BATCH.json` 在已索引的 v2 副本上核对一批计划插入的节点与边。完整审计后按需读键，不写数据或推进收据。批次上限为 4 MiB、节点与边合计 4096 行。可选 `--max-graph-bytes`、`--query-steps` 和 `--query-bytes`。业务拒绝会输出报告并以非零状态退出。行级拒绝按节点组或关系组分别给出从 1 起的行号。空批、跳号、同序号异内容等批级拒绝的 `row` 为 `null`。输入示例、预算、已提交批次重放及不支持更正等限制见[可恢复导入](../10-developer-api/02-resumable-import.md)。

### 6、在同一份快照上试算多批

需要在第二批引用第一批计划插入的节点时，使用 `--import-series-preview`。它通过 `Database::open_read_only_with_options` 将现有数据库完整读入内存，用一次调用连续试算同一个来源的批次。全程不创建数据库、不取得写者、不做恢复。大图应先估算常驻内存。只需核对单个插入批次且有索引时，可用上一节的按需命令。

假设闭库副本 `demo.pavo` 已有空表 `V(id INT64 PRIMARY KEY)` 和 `E(FROM V TO V)`，来源 `crm` 还没有收据。保存以下 UTF-8 文件为 `series.json`。

```json
{"batches":[
  {"sequence":1,"nodes":[
    {"label":"V","properties":{"id":1}},
    {"label":"V","properties":{"id":2}}
  ],"edges":[]},
  {"sequence":2,"nodes":[],"edges":[
    {"label":"E","source":["V",1],"target":["V",2],"properties":{}}
  ]}
]}
```

```bash
pavo --import-series-preview demo.pavo --source crm --input series.json
```

[Python 客户端](../../tools/python/README.md)的 `preview_import_series` 和 [TypeScript 客户端](../../tools/typescript/README.md)的 `previewImportSeries` 可以使用同一对文件。客户端返回含业务拒绝的完整结果。截断、计数或位置矛盾、预算不足以及进程异常均不返回部分结果。两端报告上限为 16 MiB，调用期间应保持输入文件不变。

输出一个 JSON 对象。上例的 `position` 为 0，`projectedPosition` 为 2。`batches` 按输入顺序列出各批的 `sequence`、`status`、实际与预计位置、变更计数和 `rejections`。第一批预计插入两个节点，第二批预计插入一条关系。重复运行仍从位置 0 开始。

- 只有 `ready` 更新预计位置。`duplicate` 命中已提交或本次临时收据。`rejected` 丢弃该批全部变化，后续仍会检查，可用同一序号修正。只要有一批被拒绝，即使后来修正，仍会输出完整报告并以非零状态退出。
- 每份输入上限 4 MiB、1 至 64 批、合计最多 65,536 行，每批最多 4,096 行。序号写在各批对象中。格式不符、未知字段、重复字段、超过输入上限或预算耗尽时不输出部分报告。空的 `nodes` 与 `edges` 组合会得到批级拒绝。
- 完整打开受 `--max-open-records` 和 `--max-graph-bytes` 约束。全部批次共享 `--query-steps` 和 `--query-bytes`，默认 2,000,000 步和 128 MiB。查询预算不限制完整开库的进程内存。`ready` 只表示本批通过逻辑校验。预览不试写，无法确认提交后的单条记录是否超过 8 MiB、逻辑总量是否仍在上限内或磁盘空间是否充足。实际提交前重新核对收据与状态，详见[可恢复导入](../10-developer-api/02-resumable-import.md)。

## 二、浏览器

[启动与协议](../../prototypes/hosts/README.md) 使用 Python 标准库。默认仅提供健康检查，显式选择 `--ui viewer` 后，从新建小图库的关闭副本加载只读查询结果。HTTP 请求只能使用固定模板，不能传 Cypher、路径或写操作。服务只监听本机，无登录和租户隔离，禁止将其暴露到公网。

## 三、AtlasGraph 本机调试

可选使用带 `docs/07-user-guide/06-pavodb.md` 的 AtlasGraph 源码。该功能已在独立本地工作区联调，不随 PavoDB 分发。按宿主说明安装依赖并构建 Web 前端，配置 `ATLAS_PAVO_RUNNER` 和 `ATLAS_PAVO_DATABASE` 为同版运行器与已关闭副本的绝对路径。仅在 `HOST=127.0.0.1`、`ATLAS_MODE=viewer` 下使用，勿同时配置 Neo4j 连接。无账号隔离，不能对外服务。

调试器支持参数化只读 Cypher、查询阶段、结果表格、画布邻居、PageRank 和 GraphRAG 示例。可从 `rag.context` 和 `algo.dijkstra`、`algo.k_shortest` 的表格回查实际节点、关系方向与证据，再返回原结果。回查最多 256 跳，要求 ID 为精确的安全整数。每个请求单独启动运行器，按只读文件和只读事务两层执行，耗时包含排队和重新打开。使用新副本后重新启动宿主。未验证容器和远程认证。后续方案见[宿主设计](../09-archive/specs/2026-12-19-hosts-design.md)。
