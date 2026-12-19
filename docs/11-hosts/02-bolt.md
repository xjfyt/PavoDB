# Bolt 直连协议子集

> **对应代码** — [协商与 PackStream](../../crates/pavodb-server/src/bolt/pack.rs) · [授权策略](../../crates/pavodb-server/src/bolt/policy.rs)
> **维护提示** — 协议、类型映射、授权范围、默认值或超时变化时同步真实驱动验证
> **最后验证** — 2026-12-20

## 一、协议边界

[回环监听](../../crates/pavodb-server/src/bolt/mod.rs)与[分帧收发](../../crates/pavodb-server/src/bolt/wire.rs)仅供本机可信环境开发验证。[官方握手](https://neo4j.com/docs/bolt/current/bolt/handshake/)固定为直接协商 Bolt 5.4，接受精确版本或涵盖它的合法区间。无匹配返回四个零字节。无效魔数直接断开。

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
- `RUN` 物化并预编码结果，事务共享工作、物化和输出预算。每条获准执行的 `RUN` 至少消耗一步，包括没有结果行的建表语句。`maxOutput` 累计限制结果的列元数据与记录帧，不计控制消息及分页摘要。执行、编码、超限或协议错误丢弃整个事务。可恢复错误后仅 `RESET` 恢复，后续常规请求先返回 `IGNORED`。认证失败、协议错误、策略失效、`GOODBYE` 关闭连接。
- 过程在已解析计划上逐个核权，`pavo.procedures` 只列出当前主体允许的可用过程。投影读在任一写入提交时作废，含仅变动行条件字段的写入。此行为保守地作废无关写入前的旧视图。全图只读事务继续使用固定快照。

## 四、本机使用与撤权

仅限受信本机。服务没有 TLS，不接受非回环监听或 HTTP 的 `--allow-network` 参数。用独立数据目录执行，目录和策略文件只授权当前账户。以下示例用 Python 在新目录中生成开发凭据，认证时读取对应值，不打印密钥。

```bash
cargo build --locked -p pavodb-server
umask 077
dir=$(mktemp -d)
python3 - "$dir/policy.json" <<'PY'
import json, secrets, sys
users = [
    dict(principal="owner", token=secrets.token_hex(32), access="write", procedures=[]),
    dict(principal="reader", token=secrets.token_hex(32), access="projected",
         procedures=["pavo.stats"], scope=[dict(table="Doc", fields=["id","title"],
             equals=[dict(field="team", value="A")])]),
]
with open(sys.argv[1], "x", encoding="utf-8") as f:
    json.dump(dict(version=1, revision=1, database="pavotest", users=users), f)
PY
target/debug/pavodb-server bolt --create --database "$dir/demo.pavo" --policy "$dir/policy.json"
```

示例中 `reader` 在 `owner` 创建匹配的 `Doc` 表之前不能读取。默认 `--listen 127.0.0.1:7669`，端口 0 可自动分配。去掉 `--create` 重开，初始无写者时只读打开。逻辑图限额 `--max-graph-bytes` 与[HTTP 模式](01-http.md)相同，启动和写入均拒绝专用知识账本表。

- `--workers` 取 1 至 16，默认 8 个并发连接槽。连接排队最多 8 条消息，每条最多 1,024 个非空分块。握手和单次收发各限 5 秒，认证后两条消息间允许空闲 300 秒。超出容量或传输时间上限直接断开。
- 从事务首条请求起按授权的 `timeoutMs` 限时，含消费结果和等待后续请求；客户端 `tx_timeout` 正数只可缩短期限。空闲事务到期释放写者，后续请求须重置。执行中收到 `RESET`、断连、进程正常退出或超时时协作取消。进入磁盘提交后不再打断，响应丢失时按业务主键核验，禁止盲目重放。
- 运维以递增的 `revision` 原子替换策略文件。每条消息、写提交和分段发送前复核，空闲连接约每 100 毫秒检查。任一连接或定时检查观察到策略文件变化后，立即停用这一版策略，恢复原文件也无法恢复旧授权。两次检查之间已恢复的瞬时变化可能无法观察到。文件缺失、不可解析、修订未递增、变更库名或向只读进程新增写者都拒绝服务。使用相同库名和更高的有效修订恢复，或关闭进程后按需重开。已经发给操作系统的字节无法撤回。
- 任一写事务进入提交阶段时，主动取消受限用户的长读并释放其空闲快照、游标和缓冲结果。即使提交失败也保守地使旧快照失效。查询结果已部分发送时若遇撤权、`RESET` 或超时，服务可直接断开连接，避免在未完成的记录中插入新的响应。
- `cargo test --locked -p pavodb-server` 覆盖状态机、值类型和专用库拒绝。运行 `python3 crates/pavodb-server/tests/bolt_smoke.py target/debug/pavodb-server` 做[真实消息回放](../../crates/pavodb-server/tests/bolt_smoke.py)。Windows 指定 `.exe` 并保留真实控制台。单独的[驱动验证](../../tools/conformance/BOLT.md)不计入原始消息测试。
- `python3 crates/pavodb-server/tests/lifecycle.py target/debug/pavodb-server` 检查[长读期间的超时、重置、撤权和断连](../../crates/pavodb-server/tests/lifecycle.py)，含慢速客户端暂停接收后及时释放写者，以及 HTTP 单工作槽取消和回滚。
- `python3 crates/pavodb-server/tests/snapshots.py target/debug/pavodb-server` 检查[固定快照与受限快照的并发行为](../../crates/pavodb-server/tests/snapshots.py)。六路受限读取各执行 80 次，只有发布写入会独占发送边界。还覆盖事务累计工作、物化与输出限额，未传完的 `COMMIT` 不能延长事务，以及 HTTP 正文和执行超时后的恢复。
- 默认构建安装 `neo4j==6.0.3` 后，运行 `python3 tools/acceptance/bolt_visibility.py --server target/debug/pavodb-server`。该[可见范围验收](../../tools/acceptance/bolt_visibility.py)使用官方驱动，把一次事务中收到的节点和关系另存为客户端 JSON，核对统计、度、检索与推理证据。变更仅对其他人可见的数据后，客户端导出与证据均须相同。缩小行、列、表和过程授权后重新查询，旧关系和旧证明须消失。客户端已保存的副本需由持有方另行管理，服务端撤权不能删除这些副本。
