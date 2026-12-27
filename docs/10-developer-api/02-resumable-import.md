# 可恢复导入

> **对应代码** — [普通图导入](../../crates/pavodb/src/import.rs) · [多批预览](../../crates/pavodb/src/import/series.rs) · [磁盘试导入](../../crates/pavodb/src/import/disk.rs) · [知识导入](../../crates/pavodb-knowledge/src/ledger/import.rs) · [故障与重放测试](../../crates/pavodb/tests/import.rs)
> **维护提示** — 来源、业务键、恢复或收据变更时更新
> **最后验证** — 2026-12-27

## 一、普通图

常驻 `Database` 可预览和提交。已索引磁盘副本的只读预览见第五节。只对可信、可回退的副本写入。每个来源用稳定的非空标识，最多 1024 字节，不含控制字符。调用方负责固定源文件与分批规则、保留可重放输入和授权来源。序号从 1 开始连续递增。单批节点与关系合计 1 至 4096 行。

### 1、预览或提交一批

```rust
use pavodb::{Budget, BulkNode, Database, ImportMode, ImportStatus, Params, json};
let db = Database::memory();
db.session().execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
let nodes = [BulkNode { label: "V", properties: Params::from_iter([("id".into(), json!(1))]) }];
let run = |mode| db.import_batch("crm", 1, &nodes, &[], mode, &Budget::default());
assert_eq!(run(ImportMode::Preview)?.status, ImportStatus::Ready);
assert_eq!(db.import_position("crm")?, 0);
assert_eq!(run(ImportMode::Commit)?.status, ImportStatus::Committed);
assert_eq!(run(ImportMode::Commit)?.status, ImportStatus::Duplicate);
assert_eq!(db.import_position("crm")?, 1);
```

先处理节点，再处理关系。节点按表和原生 INT64 或 STRING 主键匹配。关系按表、源和目的的有向组合匹配，拒绝已有平行关系的歧义、缺失端点和批内重复业务键。端点可引用同批新增节点。更新保留物理 ID 与未提供的属性，显式 NULL 仍受约束检查。更正使用下一批。来源只隔离重放记录，不隔离业务实体或读写权限。

节点处理完成后，导入器只解析一次端点。按起点比较其出度与本组不同终点的入度之和，相等时选出边。选择入边的组再按终点合并。每个选中的方向和端点最多遍历一次，每条实际访问的关系扣一步。即使从终点查找，仍核对原方向的源、目标及关系表。高入度和高出度同时出现时，确认没有平行边仍可能耗尽预算。

临时行结果、匹配表和按需建立的反向引用数组均按输入规模计入字节预算。每行直接指向相应业务键的匹配结果，写入、拒绝行号和收据摘要保持原始行序。已有节点只提供主键或已有关系没有提供任何属性时，计为未变，不复制未提供的属性。

`Preview` 固定读快照，校验行及最终唯一性，不验证磁盘可用空间。提交时重新检查。`Rejected` 整批作废，查看 `rejections` 中分组与从 1 开始的行号，批级问题不带行号。查看 `inserted`、`updated` 和 `unchanged` 可知预计或已提交的行数。序号相同且内容一致返回 `Duplicate`，保留较新的修订，内容变化或跳号拒绝。预算、取消、存储失败返回错误。提交结果不明时关闭所有句柄，重开后查询 `import_position`，重送相同序号和输入确认，禁止跳号或在外部猜测已提交位置。

普通图的新序号即使整批都为 `unchanged`，成功的 `Commit` 也会写入收据并推进来源位置。`Rejected` 和 `Duplicate` 的 `inserted`、`updated`、`unchanged` 均为 0。判断提交结果时要看 `status` 和 `position`，不能只看业务行变更数。

### 2、按顺序预览多批

第二批需要引用第一批新增的节点时，把两批一起交给 `Database::preview_import_batches`，或用[命令行多批预览](../11-hosts/00-overview.md)传入 JSON 文件。这个调用固定一个已提交快照，只在内存中逐批试算。可直接使用 `Database::open_read_only` 打开的常驻图。整个调用不申请写者，不写磁盘，不改变原图、收据或来源位置。

```rust
use pavodb::{Budget, BulkEdge, BulkNode, Database, ImportBatch, ImportStatus, Params, json};
let db = Database::memory();
let mut session = db.session();
session.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
session.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
let nodes = [1, 2].map(|id| BulkNode {
    label: "V",
    properties: Params::from_iter([("id".into(), json!(id))]),
});
let edges = [BulkEdge {
    label: "E",
    source: ("V", json!(1)),
    target: ("V", json!(2)),
    properties: Params::new(),
}];
let batches = [
    ImportBatch { sequence: 1, nodes: &nodes, edges: &[] },
    ImportBatch { sequence: 2, nodes: &[], edges: &edges },
];
let plan = db.preview_import_batches("crm", &batches, &Budget::default())?;
assert!(plan.iter().all(|p| p.report.status == ImportStatus::Ready));
assert_eq!(plan[1].report.inserted, 1);
assert_eq!(plan[1].projected_position, 2);
assert_eq!(plan[1].report.position, 0);
assert_eq!(db.import_position("crm")?, 0);
```

按原始输入顺序返回每项的 `ImportBatchPreview`。以数组位置识别批次，用 `sequence` 识别来源序号，拒绝行号仍在当前批次的节点组或关系组内从 1 起算。所有 `report.position` 都是起始快照的真实位置。`projected_position` 只表示试算到该项结束时的预计位置，不可用来确认提交、跳过已预览数据或更新外部检查点。

| `report.status` | 后续批次看到的内容 |
|---|---|
| `Ready` | 本批的行和临时收据都可见，预计位置推进到本批序号，包括整批未变的情况 |
| `Duplicate` | 现有收据或本次预览的临时收据匹配，保留之前的图与预计位置。判断是否已提交要另查实际收据 |
| `Rejected` | 丢弃本批全部改动，继续核对后续输入。下一批直接跳号会被拒绝，可以先用原序号提供修正批 |

最多 `ImportBatch::MAX_SERIES_BATCHES` 批（64），所有输入合计不超过 `ImportBatch::MAX_SERIES_ROWS` 行（65,536），重放和拒绝项也计入。空序列或超出整体上限返回 `import` 错误。整体限制内，单批为空或超过 4,096 行仍按该批 `Rejected` 处理。

所有批次共用一个 `Budget`，包括结果数组和逐批检查。预算不足、取消或存储错误使整个调用返回错误。常驻快照、写时复制及唯一性校验另有内存成本，预算字节不能替代进程内存上限。正式提交须逐批重新校验并核对真实收据。

`Ready` 只确认业务校验和收据规则。打开 v2 副本时，`max_graph_bytes` 限制已有图的逻辑值总量。预览不为预计结果执行落盘编码检查。正式提交还要满足[存储限制](../../prototypes/storage/README.md)，每条 JSON 编码值最多 8 MiB，目录、节点和关系三张表的值合计不得超过该句柄的 `max_graph_bytes`，收据也占用额度。写前另查物理可用空间，给索引、事务和文件增长留余量。预览不预留空间，逻辑总量也无法换算剩余磁盘容量。

[容量回归](../../crates/pavodb/tests/import_batches.rs)把上限设为原图的 `logical_bytes`。新增节点和引用它的下一批关系均为 `Ready`，预计位置从 1 推至 3。在同一上限下实际提交首批会返回 `storage` 错误。原图和真实位置在失败后及重开后均保持不变。

## 二、持久化与回退

普通图沿用 v2 事务。首批同时创建带格式标识的普通节点表 `PavoImportV1`，并为每批保存来源、序号和 SHA-256 内容摘要。摘要包含来源、序号、分组、行序、标签、端点与按字段名排序的标量值，区分整数、字符串与浮点值。已有同名业务表拒绝接管。当前版本的常规会话写、批插和迁移保护已认领的收据，禁止用低层接口或旧写者改动。无标签匹配、图统计和导出会包含收据，业务查询与分析必须显式限定标签。旧版回退须恢复导入前完整副本。删除业务数据不会撤销收据，修复使用新批次。

首批建表仍触发整图校验。已有收据表时，4096 条新增业务记录和一条收据均能放进[增量变更集](../../prototypes/contracts/README.md)。目录变化、变更集超限或来源不匹配仍须全量校验，额外的唯一性约束仍可扫描全表。提交由持有写者的存储层统一校验，预览在快照上单独校验。提交校验结束后和首次磁盘索引复核结束后均检查取消，不能中断已开始的同步提交。

运行 `cargo test --locked -p pavodb --test import` 复核关系匹配和三批写入恢复。4096 条带权出边中更正两条的预览用 14 步、4096 字节即可完成，13 步失败。另测多个起点共用一个终点的混合方向、平行边歧义、自环、跨表、反向边和未提供的大属性。磁盘测试检查满批最后一行出错后的重开、正确提交与重复重放。[合成基准](../../tools/bench/README.md)另测预览与常驻内存提交耗时。

恢复测试每批先触发逻辑容量限制，确认旧图与旧位置，再让子进程提交后不析构直接退出，重新打开、重发并逐项核对。该测试未模拟设备断电或底层系统磁盘耗尽。

## 三、知识账本

[知识账本](../04-modules/08-knowledge-journal.md)通过独立的 `Knowledge::import_batch(source, sequence, batch, mode, budget)` 导入。使用 `pavodb::ImportMode` 和相同的报告类型。每批 1 至 4096 条身份、文档修订、访问控制或验证策略记录，完整 JSON 上限 3 MiB。预览和提交都使用账本自身的别名唯一性、修订次序、证据及形状规则。批内重复身份、文档或授权目标逐行报告，其他语义冲突按批拒绝。新序号必须有实质变更，否则不能在格式 1 中写入可恢复事件。整批重试使用原序号。

事件名为 `pavodb/import/v1/{来源字节数}:{来源}/{20 位十进制序号}/{原事件名}`，含前缀最多 4096 字节。普通追加及预览保留这一前缀，已有事件仍能读取与复制。证据中保留完整事件名，来源不得放秘密或个人信息。按来源查询 `Knowledge::import_position` 时核对序号连续性和提交次序。该值与全局复制用 `head()` 分开。旧版回退前恢复完整副本，禁止用旧写者伪造保留事件。

`Knowledge::open_existing_with_options` 可对已有账本指定 v2 逻辑容量策略。运行 `cargo test --locked -p pavodb-knowledge --test import` 验证预览、更正、撤权、历史证据、别名区分、复制、逐批容量失败与子进程退出。普通图导入器拒绝对具有两张账本表的库写入。

## 四、真实空间不足演练

[Linux 演练程序](../../crates/pavodb-knowledge/examples/import_space.rs)只接受大小 24 MiB、名称为 `pavo-import-enospc` 的空 tmpfs。下例在允许私有挂载命名空间的专用测试机执行。构建使用普通账号，切换至该账号后运行程序。子进程退出即销毁临时挂载，不使用物理分区。

```bash
set -eu
cargo build --locked -p pavodb-knowledge --example import_space
exe=$(realpath target/debug/examples/import_space)
dir=$(mktemp -d /var/tmp/pavo-space.XXXXXXXX)
trap 'rmdir "$dir"' EXIT
sudo unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o "size=24m,nodev,nosuid,noexec,mode=0700,uid=$1" pavo-import-enospc "$2"
  cd "$2"
  exec runuser -u "$3" -- "$4"
' drill "$(id -u)" "$dir" "$(id -un)" "$exe"
```

Ubuntu 26.04.1 上用 Rust 1.98.1 调试构建复验，普通图和知识各三次写入均收到系统 `ENOSPC`，每次腾出空间、关闭、重开，核对原位置与记录，重发并再次重开验证去重。包含可见文档撤权时的提交失败，旧实例拒绝提供可见证据、检索命中、刷新状态和最新游标。

第 2 批还核对[刷新索引](../04-modules/12-knowledge-search.md)的游标。先发布允许读取的记录，在独立的权威账本上提交撤权，再把该账本与提交结果不明的本地副本交给缓存核对。即使副本检查失败，也必须拒绝先前的来源。使用新来源时，在重建前拒绝读取，重建后原记录不再命中。

该结果限于内存文件系统上的空间耗尽，不覆盖物理设备断电。一般生产写入出现结果不明时须以重开后的状态为准，两种提交结果都需要准备处理。

## 五、已索引磁盘副本的单批预览

`0.1.0-preview.1` 的 `DiskImport` 用于在已关闭、建好索引的 v2 普通图合成副本上核对单批输入。它只提供读取位置和预览两个操作。审计或查找失败直接返回错误，不回退到常驻打开，不修复索引，不申请写者。

### 1、快照与结果

以下例子假定文件内已有 `V(id INT64 PRIMARY KEY)`。先完整审计一次，再对同一快照按批给定独立的预算。

```rust
use pavodb::{Budget, BulkNode, DiskImport, Params, RecordReader, StoreOptions, json};
let file = RecordReader::open_with_options(
    "fixture.pavo", StoreOptions::default().with_max_open_records(0),
)?;
let audit = Budget::new(usize::MAX, usize::MAX);
let preview = DiskImport::new(&file, &audit)?;
let position = preview.import_position("crm", &Budget::default())?;
let rows = [BulkNode {
    label: "V",
    properties: Params::from_iter([("id".into(), json!(1))]),
}];
let report = preview.preview_batch("crm", position + 1, &rows, &[], &Budget::default())?;
assert_eq!(report.position, position);
```

`import_position` 核对收据表形状和格式标识，按来源在连续序号内二分查找。没有收据表时返回 0。已有同名业务表、知识账本或无效来源返回错误。旧序号先以原始行序和内容核对持久收据。即使业务记录后来被其他批次更正，原批重放仍返回 `Duplicate`。复用序号修改内容、跳号、空批或合计超过 4096 行返回整批 `Rejected`。

新序号只接受新增和未变。按表和原生主键合并点查，工作图只保留相关表、命中节点及每个目标有向业务键至多两条旧关系。若同一批目标中没有其他端点对共用该起点或该终点，同一有向端点对的多个关系表共用一次出、入索引交集。按边身份合并查找，只解码交集。其余目标把相同起点或终点合并为一组，选择分组数较少的方向，平局从终点查。不存在的关系表和不允许的端点组合不触发邻接遍历。排除平行边需要读完整组，只有组内每个键均已确定存在平行边才可提前结束。热点节点仍可能耗尽预算。节点和关系各自按输入顺序判定，关系可用本批新端点。行号分组从 1 开始，批级错误无行号。

局部数据不足以证明全表唯一性。若显式输入的节点表或关系表含额外 `UNIQUE`，先列出命中此限制的全部行，拒绝整批并停止，不再校验其他业务行。通过这项检查后，复用常驻导入的类型、非空、端点、重复键和属性比较规则。省略属性保留旧值。提供属性后若规范化的记录发生变化，按行拒绝更正。`updated` 恒为 0。`Ready` 只表示本批在这份快照上可接受，没有预留磁盘空间。

每次调用结束时丢弃工作图。预览不落收据，不推进来源，不向下一次预览暴露本批记录。4097 行不能自动拆成两个相互可见的批次。需要持续推进位置或更正时，另用第一节的常驻导入，在持有写者时重新校验。

### 2、命令行与复核

[命令行入口](../../crates/pavodb/src/bin/pavo/disk_import.rs)每次打开一个文件、审计一次、预览一批。假定合成图还有 `E(FROM V TO V)`，将输入保存为 UTF-8 的 `batch.json`。

```json
{
  "nodes": [
    {"label": "V", "properties": {"id": 1}},
    {"label": "V", "properties": {"id": 2}}
  ],
  "edges": [
    {"label": "E", "source": ["V", 1], "target": ["V", 2], "properties": {}}
  ]
}
```

```bash
pavo --disk-import-preview fixture.pavo --source crm --sequence 1 --input batch.json
```

两组数组和每行的全部结构字段都必填。端点是标签和 INT64 或 STRING 主键组成的二元数组。重复字段、未知结构字段、输入超过 4 MiB 或合计超过 4096 行会在打开库前退出。`--max-graph-bytes` 限制已有库的逻辑字节。`--query-steps` 和 `--query-bytes` 默认分别为 2,000,000 步和 128 MiB，计入预览中的位置读取、输入摘要、索引读取及工作图估算。文件解析和初始完整审计独立于预览预算。预算字节与操作系统的内存峰值需分别测量。

结构有效时输出一行 JSON。`ready`、`duplicate` 成功退出。业务拒绝输出 `rejected` 及 `rejections` 后以非零状态退出。参数、输入结构、存储和预算错误只向标准错误报告，以非零状态退出。没有 `--write` 参数。

用 `cargo test --locked -p pavodb --test import --test disk_import --test disk_import_cli` 复核常驻对照、收据、输入边界和副本字节不变性。另可对[合成负载](../../tools/bench/README.md)中已验证的 `splitmix64-spokes-v1` 副本运行[规模用例](../../crates/pavodb/examples/disk_import.rs)。

```bash
cargo build --locked --release -p pavodb --example disk_import
target/release/examples/disk_import fixture.pavo
```

示例记录一次全审计和各批的状态、计数、首个拒绝位置及预算使用量。外层另行限制进程内存，采集 I/O、临时空间与内存峰值，并对照前后文件摘要。示例不创建数据库或临时工作文件。

### 3、多批输入的可见性

要预判第二批能否引用第一批的新节点，先确定两批使用哪份数据。[多批回归](../../crates/pavodb/tests/import_batches.rs)从同一合成原件出发，分别核对两种流程。

- 独立预览时，来源已提交到 1，两批都在原件上用序号 2 试算。直接把第二批改成序号 3 会先遇到跳号，无法判断端点是否存在。
- 累积核对时，在只读常驻图上用第一节的 `preview_import_batches` 一次传入序号 2 和 3。另在单独的常驻副本上提交第一批，重开确认位置为 2，再预览并提交第二批。比较各批预测与副本结果，原件全程只读。`DiskImport::preview_batch` 仍只看一批。

[多批模型对照](../../crates/pavodb/tests/import_series_model.rs)覆盖两个已有来源和 1 至 64 的每种批次数。在独立内存库按序提交，逐批核对计数、拒绝顺序、实际与假设位置，并检查另一来源及预览原图。可执行 `cargo test --locked -p pavodb --test import_series_model` 复验。

例如原件已有节点 0，输入依次为节点 1 至 4096，以及从 0 指向 4096 的关系。4097 行整批被拒。切分位置决定了第二批能否独立通过。

| 第一批行数 | 第二批内容 | 独立预览第二批 | 首批提交到副本后预览第二批 |
|---|---|---|---|
| 4095 | 节点 4096 和关系 | 可插入 2 行 | 可插入 2 行 |
| 4096 | 仅关系 | 关系组第 1 行缺端点 | 可插入 1 行 |

运行 `cargo test --locked -p pavodb --test import_batches` 还会核对末行失败后原序号重试、跨批同键、平行关系和旧序号重放。常驻副本可更正已有属性，也能检查额外唯一约束。按需预览保留这两类拒绝。副本上的提交不会推进原件位置，正式导入仍要重新验证。
