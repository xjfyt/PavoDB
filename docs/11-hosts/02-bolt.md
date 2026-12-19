# Bolt 直连协议子集

> **对应代码** — [协商与 PackStream](../../crates/pavodb-server/src/bolt/pack.rs) · [授权策略](../../crates/pavodb-server/src/bolt/policy.rs)
> **维护提示** — 协议、类型映射、授权范围、默认值或超时变化时同步真实驱动验证
> **最后验证** — 2026-12-20

## 一、协议边界

编码和策略模块可用 `cargo test --locked -p pavodb-server bolt::` 单独复验。驱动实测和服务入口需另外核对。[官方握手](https://neo4j.com/docs/bolt/current/bolt/handshake/)固定为直接协商 Bolt 5.4，接受精确版本或涵盖它的合法区间。无匹配返回四个零字节。无效魔数直接断开。

[PackStream v1](https://neo4j.com/docs/bolt/current/packstream/) 映射 NULL、布尔、有符号 64 位整数、有限双精度、UTF-8、列表和字符串键映射。节点、关系和路径保持 PavoDB 的[对象结构](../10-developer-api/00-overview.md)。超界整数、非有限浮点、字节数组、时空结构等不能无损表示的类型拒绝转换。输入最多 2 MiB、32 层、65,536 个值（含键名），不按未验证的长度预分配。拒绝重复键、非法 UTF-8 和多余尾部。

## 二、授权文件

仅使用可信管理员独占维护的本地 UTF-8 JSON 普通文件，最多 64 KiB。`version` 固定 1，`revision` 是正整数，`database` 是逻辑库名。`users` 为 1 至 128 项名单，各项须有唯一的 `principal` 和不同的 `token`（32 至 256 个无空白可见 ASCII 字符）。使用随机值，限制文件读取权限，禁止在命令行、诊断、报告或仓库中保存令牌。

- `access` 明确取 `write`（全库读写）、`read`（全库只读）或 `projected`（投影只读）。仅 `projected` 使用必填数组 `scope`。每项有 `table`、字段名数组 `fields` 和可选的 `equals` 数组。条件项由 `field` 和 `value` 组成，规则详见[只读投影](../10-developer-api/01-projected-reads.md)。
- 必填数组 `procedures` 逐名授权，含目录内省和分析过程，空数组拒绝全部过程。仅 ASCII 大小写折叠。
- 每用户可设 `maxSteps`（1 至 2,000,000）、`maxBytes`（1 至 134,217,728）和 `maxOutput`（64 至 8,388,608），缺省取各自上限。`timeoutMs` 范围 10 至 120,000 毫秒，默认 15,000。工作和物化用量是估算值，进程另需资源限制。
