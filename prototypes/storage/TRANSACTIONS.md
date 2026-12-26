# 快照与并发

> **对应代码** — [写事务和快照](src/lib.rs) · [按需点写](src/reader/point_write.rs) · [提交与恢复](README.md) · [并发回归](src/tests/concurrency.rs) · [点写回归](src/tests/point_write.rs)
> **维护提示** — 写者所有权、可见时点或失败后的恢复步骤变化时同步维护
> **最后验证** — 2026-12-26

## 一、何时可见

同一个 `Store` 和它的克隆共享一个写者名额和一份当前已提交图的引用。下列规则只适用于这个进程内的存储实例。独立打开数据库仍遵循[文件锁规则](README.md)。

| 阶段 | 新调用 `snapshot()` | 另一写者调用 `begin()` |
|---|---|---|
| 写者修改私有图、校验和准备磁盘事务 | 上次提交的版本 | 立即返回 `transaction` |
| redb 同步提交中，尚未替换快照 | 上次提交的版本 | 立即返回 `transaction` |
| 替换快照或封存句柄 | 可能等待短暂的写锁 | 立即返回 `transaction` |
| 正常发布并释放写者后 | 新版本 | 可取得写者名额 |
| 提交结果不确定，已封存并释放写者 | 返回 `storage` | 返回 `storage`，须关闭重开 |

读者仅在取得引用时短暂持有读锁。已经取得的快照始终可读，包括提交结果不确定时。读者拿到旧图后可以跨过多次提交继续查询，旧页和旧索引的内存也会保留至最后一个引用释放。调用方应尽快丢弃不再需要的快照。

## 二、失败和恢复

写者从取得名额直到提交或丢弃事务都独占这个名额。释放名额前，写者按下列情况处理共享状态。

[普通图导入](../../docs/10-developer-api/02-resumable-import.md)的写事务复用同一个提交入口。存储层在图校验前后以及首次磁盘索引复核后检查导入预算中的取消标志。此时取消仍可以直接丢弃私有图。磁盘暂存及同步提交一旦开始，就不能靠取消推断结果。可运行 `cargo test --locked -p pavodb-storage cancelled_import` 复核取消、重开和下一次提交。

- 主动丢弃事务、校验或准备失败时保留原快照。后续写者可重试。
- 同步提交成功后才替换当前图指针。先前返回的快照不受修改。旧引用在锁外释放。
- 一旦进入最终持久化步骤，若返回错误或发生可展开的 panic，在释放写者前封存所有共享句柄。关闭并重新打开数据库，核对实际提交结果。即便调用方收到错误，也有可能已经成功落盘，直接重放可能造成重复写入。
- 进程被强制终止或编译为 panic 中止模式时不依赖析构执行。此类故障需通过[进程中断测试和单独恢复验收](../../docs/06-build/02-platform-validation.md)核对。

## 三、回归方法

在仓库根目录运行以下命令。

```bash
cargo test --locked -p pavodb-storage concurrency
```

测试在持久化回调中启动另一线程，检查写者冲突和新读者能否立即获取读锁，保留旧快照跨过真实 redb 提交，核对删除后的邻接及重开结果。另有落盘成功后模拟丢失确认、同步阶段展开 panic、丢弃事务和校验失败的回归。用同步事件确认顺序，不按磁盘耗时推测执行阶段。

## 四、按主键修改单个定长整数

`pavodb_storage::PointWriter` 是独立的 Rust 存储入口，供大图上的有限更新使用。调用方显式选择该接口。常驻 `Store`、Cypher 会话、磁盘只读查询和既有事务边界保持各自原有行为。

```rust
use pavodb_contracts::{Budget, Result, json};
use pavodb_storage::{PointWriter, StoreOptions};
use std::path::Path;

fn update(path: &Path) -> Result<()> {
    let audit = Budget::new(80_000_000, 3_000_000_000);
    let options = StoreOptions::new(1 << 30)?;
    let writer = PointWriter::open_with_options(path, options, &audit)?;
    let key = json!(7);
    let pinned = writer.snapshot()?;
    writer.set_i64("V", &key, "score", 1000008, &Budget::default())?;
    let current = writer.snapshot()?;
    assert_eq!(pinned.get_by_primary_key("V", &key, &Budget::default())?.unwrap()["score"], 1000007);
    assert_eq!(current.get_by_primary_key("V", &key, &Budget::default())?.unwrap()["score"], 1000008);
    Ok(())
}
```

示例假定 `V.id` 为整数主键，节点 7 当前 `score` 为 1000007。打开和每次写入各用独立预算。打开时独占现有 v2 文件，按既有流程恢复，读取完整目录并流式校验所有实体、端点、主键、两张邻接表、可选索引和统计。目录至多 1024 表、序列化定义共 1 MiB。拒绝含约束的目录、未知表或索引配置、额外元数据键、未建索引、标记失效或逐项校验错误的文件。旧写者使标记失效时，先按[索引合同](INDEX.md)离线核查并显式重建所需索引。若发现失效的可选表残留，需明确指定要恢复的字段或清除可选索引。

`PointWriter::open` 和 `open_profiled` 都会先[独占打开写后端](src/disk.rs)，再[审核版本和索引](src/reader/point_write.rs)。合法 v2 文件即使因无索引而未能创建写者，底层也可能更新文件内容。需要保存原件时，在关闭的副本上尝试写者或恢复。只读访问用 `RecordReader`，需要完整索引核对时调用 `RecordReader::verify_indexes`。旧格式与未知格式继续拒写。见[两版文件核对](../../docs/08-progress/19-integrated-preview.md)。

`set_i64` 只按现有节点表的精确类型主键定位一条记录。缺失主键、类型错误、空值、非规范记录编码、修改主键、非 `INT64` 字段、已建可选索引的字段、变化后 JSON 长度不同均拒绝。相同值返回零变更。仅当类型、原记录字节和修改后长度全部匹配时才写一条实体。身份、索引字段、端点、逻辑长度和两份索引标记均保持一致。不提供插入、删除或任意查询更新。

同一节点表、同一字段可调用 `set_i64_batch`，传入 1 至 `PointWriter::MAX_BATCH_ROWS`（4,096）个不同的主键和值。每行沿用单行限制，按节点物理 ID 拒绝重复目标，包含相同值的行。输入上限计入不变行，返回的变更数和编码字节只计实际改变的行。全批共用一次预算、至多一次同步提交和一次版本发布。全部值不变时不提交。多行去重额外按每项 8 字节收取 ID 预算，实际内存还包括集合、行缓冲与底层事务。校验、取消或预算在提交前失败会中止整批。调用方分成多批时，每批分别提交。

```rust
// 两行必须都存在，原值与新值逐个等宽。
let changes = [(json!(7), 1000008), (json!(9), 1000010)];
let stats = writer.set_i64_batch("V", "score", &changes, &Budget::default())?;
```

每次写入持单写者名额，竞争写者立即失败。最后一次预算和取消检查发生在提交前。随后使用同步提交并刷新读快照，落盘或刷新结果不确定时封存该句柄。释放所有快照和写者后重开核对，避免直接重放。已发布快照持有固定的 redb 读事务，跨多次提交保留旧值与游标顺序。新读者在同步阶段仍能取得上次发布的版本。`PointSnapshot` 借用写者并可按 `RecordReader` 使用，不能脱离所有者。长读推迟旧页回收，固定许多版本会增加内存与磁盘占用。

每次发布时重开当前版本的所有 redb 表，核对元数据、记录数、可选索引定义和统计，以及目录每个键对应的原始字节。只有已验证的不可变目录对象在快照间共享。持有旧快照仍会固定旧读事务。

该路径不构造常驻实体图。仍需为打开时的全量审计、目录、16 MiB 页缓存、当前记录、快照和 redb 事务留出资源。累计计费预算、图逻辑字节和进程内存限额各自独立。可运行 `cargo test --locked -p pavodb-storage point_write` 复核正常提交、旧写者、损坏索引、提交前回滚、进程中断和丢确认恢复。
