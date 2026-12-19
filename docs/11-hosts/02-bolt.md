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

## 三、单连接事务

按[消息规范](https://neo4j.com/docs/bolt/current/bolt/message/)实现[消息解码](../../crates/pavodb-server/src/bolt/state/message.rs)和[事务状态](../../crates/pavodb-server/src/bolt/state.rs)，以[连接状态](https://neo4j.com/docs/bolt/current/bolt/server-state/)约束调用顺序。

- `HELLO` 后用 `LOGON` 进行 basic 认证。无活动事务时可 `LOGOFF`，再以新身份认证。未指定数据库名使用策略中的逻辑库，其他库、模拟用户、非空书签和未知选项拒绝。不返回书签，不提供集群路由、事务计数或因果一致性承诺。
- `RUN` 自动事务在最后一页 `PULL` 或 `DISCARD` 时提交。显式 `BEGIN` 一次最多 128 条语句，允许多个结果同时打开；先拉完或丢弃所有结果再 `COMMIT`，可用 `ROLLBACK` 放弃全部。客户端 `mode=r` 只能进一步收窄权限。每个显式结果的 `qid` 在连接内不复用。省略或用 -1 表示最近的结果。分页行数 `n` 为正整数或 -1（全部）。
- `RUN` 物化并预编码结果，事务共享工作、物化和输出预算。`maxOutput` 累计限制结果的列元数据与记录帧，不计控制消息及分页摘要。执行、编码、超限或协议错误丢弃整个事务。可恢复错误后仅 `RESET` 恢复，后续常规请求先返回 `IGNORED`。认证失败、协议错误、策略失效、`GOODBYE` 关闭连接。
- 过程在已解析计划上逐个核权，`pavo.procedures` 只列出当前主体允许的可用过程。投影读在任一写入提交时作废，含仅变动行条件字段的写入。此行为保守地作废无关写入前的旧视图。全图只读事务继续使用固定快照。
