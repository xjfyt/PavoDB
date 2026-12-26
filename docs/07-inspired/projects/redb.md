# redb

> **维护提示** — 候选版本与提交策略变化时更新
> **最后验证** — 2026-12-26

## 一、试验依据

[数据库接口](https://docs.rs/redb/latest/redb/struct.Database.html)提供读写事务。[持久性设置](https://docs.rs/redb/latest/redb/enum.Durability.html)区分立即持久化和较弱模式。首轮实验需固定具体版本、存储配置与锁文件，使用同步确认的提交口径。

## 二、需要实测的边界

对照写入放大、按前缀遍历、长读快照、崩溃后重开、写者繁忙时取消等待。库级事务承诺不能替代对图索引与图约束的一致性测试。M1 路线 B 采用 redb 5.0.1，许可证 MIT 或 Apache-2.0。v1 通过偏移后端保存整图快照。v2 使用独立目录、节点、边和元数据表，按记录写入。见[实现](../../../prototypes/storage/README.md)。

## 三、按需开库的读取范围

2026-12-26 对照锁定的 redb 5.0.1 与 [ReadableTable](https://docs.rs/redb/latest/redb/trait.ReadableTable.html) 的 `first`、`last`、`iter`。已采用的做法是在同一只读快照上从关系实体表取得首末键，并在逐行遍历时复核顺序、范围和总数。节点与关系身份碰撞只需在可能重叠的范围内查一次。连续身份可尝试以精确的两端编号顺扫邻接，其他输入退回分批或逐键核对。详见[索引审计合同](../../../prototypes/storage/INDEX.md)。

首末键不足以证明表内连续或两个方向都正确。边界检查、无空洞条件、计费与检测不一致的责任仍在 PavoDB。这次只改变读取路径，未更换持久化设置、引入新文件或升级依赖。

## 四、对重复端点减少查找

2026-12-26 分别对照 redb 5.0.1 锁定源码中的 [`range`](https://github.com/cberner/redb/blob/5b78ec8227d473b9db7cc85e91befc460df82c98/src/table.rs#L514-L549) 和 [`lower_bound`](https://github.com/cberner/redb/blob/5b78ec8227d473b9db7cc85e91befc460df82c98/src/table.rs#L555-L573)。前者用于[比较分组阈值](../../09-archive/plans/2026-12-26-next-experiments.md)。后者的包含式下界允许从预期的第一个键开始读取，适合已经按端点、边编号排序的批次。

PavoDB 的[关系核对](../../../prototypes/storage/src/index/audit.rs)只在同一批次同一方向的连续多键组中推进游标。一次下界定位不能证明预期键存在，仍要逐项比对完整键、检查总数、响应取消。意外键或到达表尾时对当前项重新做精确查找，保留原缺失诊断。独立端点、宽键和稠密顺扫另走原有路径。[两套平台的分组实测](../../08-progress/18-audit-and-pagination.md)区分批内端点出现次数、文件分布与进程耗时。这些结果不适用于未测的存储引擎或数据布局。
