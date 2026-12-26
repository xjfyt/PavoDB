# 可恢复导入

> **对应代码** — [普通图导入](../../crates/pavodb/src/import.rs) · [知识导入](../../crates/pavodb-knowledge/src/ledger/import.rs) · [故障与重放测试](../../crates/pavodb/tests/import.rs)
> **维护提示** — 来源、业务键、恢复或收据变更时更新
> **最后验证** — 2026-12-26

## 一、普通图

Rust 预览接口使用常驻 `Database`。只对可信、可回退的副本写入。每个来源用稳定的非空标识，最多 1024 字节，不含控制字符。调用方负责固定源文件与分批规则、保留可重放输入和授权来源。序号从 1 开始连续递增。单批节点与关系合计 1 至 4096 行。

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

Ubuntu 26.04.1 上用 Rust 1.98.1 调试构建复验，普通图和知识各三次写入均收到系统 `ENOSPC`，每次腾出空间、关闭、重开，核对原位置与记录，重发并再次重开验证去重。包含可见文档撤权时的提交失败，旧实例拒绝提供可见证据、检索命中、刷新状态和最新游标。该结果限于内存文件系统上的空间耗尽，不覆盖物理设备断电。一般生产写入出现结果不明时须以重开后的状态为准，两种提交结果都需要准备处理。
