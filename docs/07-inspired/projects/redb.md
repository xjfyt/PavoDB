# redb

> **维护提示** — 候选版本与提交策略变化时更新
> **最后验证** — 2026-12-27

## 一、试验依据

[数据库接口](https://docs.rs/redb/latest/redb/struct.Database.html)提供读写事务。[持久性设置](https://docs.rs/redb/latest/redb/enum.Durability.html)区分立即持久化和较弱模式。首轮实验需固定具体版本、存储配置与锁文件，使用同步确认的提交口径。

## 二、需要实测的边界

对照写入放大、按前缀遍历、长读快照、崩溃后重开、写者繁忙时取消等待。库级事务承诺不能替代对图索引与图约束的一致性测试。M1 路线 B 采用 redb 5.0.1，许可证 MIT 或 Apache-2.0。v1 通过偏移后端保存整图快照。v2 使用独立目录、节点、边和元数据表，按记录写入。见[实现](../../../prototypes/storage/README.md)。

## 三、按需开库的读取范围

2026-12-26 对照锁定的 redb 5.0.1 与 [ReadableTable](https://docs.rs/redb/latest/redb/trait.ReadableTable.html) 的 `first`、`last`、`iter`。已采用的做法是在同一只读快照上从关系实体表取得首末键，并在逐行遍历时复核顺序、范围和总数。节点与关系身份碰撞只需在可能重叠的范围内查一次。连续身份可尝试以精确的两端编号顺扫邻接，其他输入退回分批或逐键核对。详见[索引审计合同](../../../prototypes/storage/INDEX.md)。

首末键不足以证明表内连续或两个方向都正确。边界检查、无空洞条件、计费与检测不一致的责任仍在 PavoDB。这次只改变读取路径，未更换持久化设置、引入新文件或升级依赖。

## 四、对重复端点减少查找

2026-12-26 分别对照 redb 5.0.1 锁定源码中的 [`range`](https://github.com/cberner/redb/blob/5b78ec8227d473b9db7cc85e91befc460df82c98/src/table.rs#L514-L549) 和 [`lower_bound`](https://github.com/cberner/redb/blob/5b78ec8227d473b9db7cc85e91befc460df82c98/src/table.rs#L555-L573)。前者用于[比较分组阈值](../../09-archive/plans/2026-12-26-next-experiments.md)。后者的包含式下界允许从预期的第一个键开始读取，适合已经按端点、边编号排序的批次。

在 `06ab0b8` 中，[关系核对](../../../prototypes/storage/src/index/audit.rs)先在同一批次、同一方向上沿排序后的完整二元组连续推进，允许相邻端点不同。每项比对完整键、核对总数并响应取消。遇到意外键或表尾，精确回查当前项并保留原缺失诊断。本方向本批余下的部分再按同端点分组核查，单键做点查。压缩与全宽键均适用。稠密顺扫另走原有路径。[两套平台的分组实测](../../08-progress/18-audit-and-pagination.md)区分批内端点出现次数、文件分布与进程耗时。这些结果不适用于未测的存储引擎或数据布局。

## 五、按写入位置验证提交和关闭

2026-12-27 对照 redb 5.0.1 的 [StorageBackend](https://github.com/cberner/redb/blob/5b78ec8227d473b9db7cc85e91befc460df82c98/src/db.rs#L68-L84)。[点写测试](../../../prototypes/storage/src/tests/point_io.rs)在 PavoDB 自有文件后端外记录对 `write`、`set_len`、`sync_data` 的调用，在选中位置模拟错误。相同的同步操作可能发生在扩容、提交或关闭期间，不能用调用名判定是否收到成功回执。准备阶段在另一份副本上先试算到回滚，成功路径和各故障路径分开核对。验收规则见[快照与并发](../../../prototypes/storage/TRANSACTIONS.md)。没有修改 redb 或生产后端的持久性。
