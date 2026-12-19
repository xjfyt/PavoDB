# redb

> **维护提示** — 候选版本与提交策略变化时更新
> **最后验证** — 2026-12-19

## 一、试验依据

[数据库接口](https://docs.rs/redb/latest/redb/struct.Database.html)提供读写事务。[持久性设置](https://docs.rs/redb/latest/redb/enum.Durability.html)区分立即持久化和较弱模式。首轮实验需固定具体版本、存储配置与锁文件，使用同步确认的提交口径。

## 二、需要实测的边界

对照写入放大、按前缀遍历、长读快照、崩溃后重开、写者繁忙时取消等待。库级事务承诺不能替代对图索引与图约束的一致性测试。M1 路线 B 采用 redb 5.0.1，许可证 MIT 或 Apache-2.0。v1 通过偏移后端保存整图快照。v2 使用独立目录、节点、边和元数据表，按记录写入。见[实现](../../../prototypes/storage/README.md)。
