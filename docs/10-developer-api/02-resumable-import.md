# 可恢复导入

> **对应代码** — [普通图导入](../../crates/pavodb/src/import.rs) · [故障与重放测试](../../crates/pavodb/tests/import.rs)
> **维护提示** — 来源、业务键、恢复或收据变更时更新
> **最后验证** — 2026-12-21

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

`Preview` 固定读快照，校验行及最终唯一性，不验证磁盘可用空间。提交时重新检查。`Rejected` 整批作废，查看 `rejections` 中分组与从 1 开始的行号，批级问题不带行号。查看 `inserted`、`updated` 和 `unchanged` 可知预计或已提交的行数。序号相同且内容一致返回 `Duplicate`，保留较新的修订，内容变化或跳号拒绝。预算、取消、存储失败返回错误。提交结果不明时关闭所有句柄，重开后查询 `import_position`，重送相同序号和输入确认，禁止跳号或在外部猜测已提交位置。

## 二、持久化与回退

普通图沿用 v2 事务。首批同时创建带格式标识的普通节点表 `PavoImportV1`，并为每批保存来源、序号和 SHA-256 内容摘要。摘要包含来源、序号、分组、行序、标签、端点与按字段名排序的标量值，区分整数、字符串与浮点值。已有同名业务表拒绝接管。当前版本的常规会话写、批插和迁移保护已认领的收据，禁止用低层接口或旧写者改动。无标签匹配、图统计和导出会包含收据，业务查询与分析必须显式限定标签。旧版回退须恢复导入前完整副本。删除业务数据不会撤销收据，修复使用新批次。

运行 `cargo test --locked -p pavodb --test import` 复核三批写入。每批先触发逻辑容量限制，确认旧图与旧位置，再让子进程提交后不析构直接退出，重新打开、重发并逐项核对。该测试未模拟设备断电或底层系统磁盘耗尽。
