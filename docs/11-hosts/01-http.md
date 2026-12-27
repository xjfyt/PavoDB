# 独立 HTTP 数据库服务

> **对应代码** — [启动和请求调度](../../crates/pavodb-server/src/main.rs) · [配置](../../crates/pavodb-server/src/config.rs) · [请求解码](../../crates/pavodb-server/src/request.rs) · [事务](../../crates/pavodb-server/src/transaction.rs) · [客户端验证](../../crates/pavodb-server/tests/smoke.py)
> **维护提示** — 变更鉴权、超时、大小上限、权限、事务提交点或协议版本时更新正文和真实进程用例
> **最后验证** — 2026-12-27

## 一、启动

`pavodb-server` 默认提供 HTTP/1.1 服务。一个进程打开一个本地数据库，客户端只提交 Cypher 和参数。默认仅在 `127.0.0.1:7668` 监听，不接受浏览器来源。只适合可信环境的开发验证，没有 TLS、细粒度授权、多租户隔离、复制或高可用。不要直接暴露到公网。它不实现 Neo4j 的 HTTP API。[Bolt 直连模式](02-bolt.md)需要单独启动。

两种模式都通过[目录检查](../../crates/pavodb-server/src/catalog.rs)保护专用知识账本。启动时发现 `PavoKnowledgeMeta` 或 `PavoKnowledgeCommit` 任意一张表（ASCII 大小写不敏感）即拒绝提供服务。写请求创建这些表返回 403，整批回滚。专用表中可能含历史证据与访问控制信息，不能作为普通图直接查询。

在仓库根目录用临时目录试运行。需要 Rust、Python 3 和 curl。示例在子进程启动时启用写入。请保存当前 shell 的 `dir` 与 `pid`，示例结束后正常关停。只需要查询和目录内省时可给构建命令追加 `--no-default-features`。

```bash
cargo build --release --locked -p pavodb-server
umask 077
dir=$(mktemp -d)
python3 - "$dir" <<'PY'
from pathlib import Path
import secrets, sys
for role in ("read", "write"):
    token = secrets.token_hex(32)
    (Path(sys.argv[1]) / role).write_text(token)
    (Path(sys.argv[1]) / (role + ".header")).write_text("Authorization: Bearer " + token + "\n")
PY
target/release/pavodb-server --database "$dir/demo.pavo" --create \
  --read-token-file "$dir/read" --write-token-file "$dir/write" &
pid=$!
```

等终端显示监听地址后执行。第一次请求在单个事务中创建表和节点，第二次使用只读凭据读取结果。

```bash
curl -fsS -H @"$dir/write.header" -H 'Content-Type: application/json' \
  http://127.0.0.1:7668/v1/transaction \
  -d '{"readOnly":false,"statements":[{"query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"},{"query":"CREATE (:V {id:$id})","params":{"id":7}}]}'
curl -fsS -H @"$dir/read.header" -H 'Content-Type: application/json' \
  http://127.0.0.1:7668/v1/query \
  -d '{"query":"MATCH (v:V {id:$id}) RETURN v.id AS k","params":{"id":7}}'
kill -TERM "$pid"
wait "$pid"
```

去掉 `--create` 可重开已有库。再去掉 `--write-token-file` 则以只读文件模式打开，不执行恢复。不要把令牌、请求头或图文件放入版本库。

## 二、请求与响应

除健康检查外必须恰有一个 `Authorization: Bearer <token>`。读令牌允许查询整个库，写令牌同时允许读写。协议不接受查询字符串、`Origin` 或压缩请求体。POST 使用 UTF-8 和单个 `Content-Type: application/json`。请求体与 `statements` 中的每一项必须是 JSON 对象，拒绝以字段位置表示的数组、未知字段及重复字段。`params` 可省略，提供时须为对象，参数对象及数组中嵌套的对象都不允许出现解码后同名的字段。参数值可以是 JSON null，缺参采用严格模式。用参数传入数据。跨语言消费者需保留 64 位整数精度。单条和事务请求中超出[原始 JSON 整数范围](../10-developer-api/00-overview.md)的输入返回 HTTP 400 和 `protocol`，批次内各条都不会执行。

| 方法及路径 | 请求和行为 |
|---|---|
| `GET /healthz` | 不鉴权。返回进程可达状态，不执行数据库检查 |
| `GET /v1/status` | 协议 `version`、当前凭据 `writable`、本次启动的 v2 逻辑值字节限额 `maxGraphBytes`、工作槽 `workers`、空闲槽 `available`、进入数据库任务后的成功 `completed` 和错误 `errors` 请求数。拒绝鉴权等前置错误不计 |
| `POST /v1/query` | 一条只读语句，必填 `query`，可选 `params`。写令牌也不能在此写入 |
| `POST /v1/explain` | 与查询相同的输入。按当前目录返回[逻辑计划](../10-developer-api/00-overview.md)，允许解释写语句，不执行 |
| `POST /v1/transaction` | `statements` 为 1 至 128 项查询数组。`readOnly` 默认 true，只有显式 false 且已用写令牌才允许写入。每个请求独立会话及事务，不在连接间保留事务 |

查询和事务的成功响应按语句顺序返回，空结果也保留对应位置。以下为示例的第二次响应。

```json
{"ok":true,"results":[{"columns":["k"],"rows":[[7]]}]}
```

失败返回 `{"ok":false,"stage":"…","error":"…"}`。能够定位到单条语句时，额外返回从 0 开始的 `statementIndex`。例如批次第二条触发主键冲突，响应为 409，`stage` 为 `constraint`，`statementIndex` 为 1，第一条的修改也会回滚。协议解码、事务开启或提交等批次级错误无此字段。存储错误不回传具体数据库路径和底层原因。

| HTTP 状态 | 含义 |
|---|---|
| 400、415 | 请求字段或正文无效、正文类型不支持 |
| 401、403 | 缺少有效凭据、操作或来源被拒绝。401 返回 `WWW-Authenticate: Bearer` |
| 404、405 | 未知路径、方法不允许。405 在 `Allow` 中返回支持的方法 |
| 408、504 | 读取正文超时、执行已协作取消 |
| 409、422 | 约束或事务冲突、语句错误 |
| 413 | 正文或语句过大、执行或响应预算超限 |
| 500、503 | 内部或存储错误、工作槽已满 |

服务按请求头提前拒绝时，无需等请求体到齐就返回错误。正常结束连接时，在关闭发送方向后最多用 250 毫秒丢弃 2 MiB 尾部数据，避免 Windows 客户端分段发送时丢失拒绝应答。撤权和超时不等待尾部。底层 HTTP 解析失败或连接已断开时可能没有 JSON 响应。

## 三、配置、提交与故障

- `--database PATH` 和 `--read-token-file FILE` 必填。可选 `--write-token-file FILE`。两个文件必须不同值，各含 32 至 256 个无空白可见 ASCII 字符，可带一个 LF 或 CRLF 行尾。建议使用随机十六进制值，通过仅进程所有者可读的文件挂载，更新后重启。`--create` 需要写令牌且拒绝覆盖已有文件。
- 服务在鉴权、提交前和返回结果前复核本地令牌文件，运行时还约每 100 毫秒检查一次。检测到任一令牌值变化、文件消失、格式错误或不可读，立即停用本进程的全部读写授权并断开存量连接，之后受保护接口返回 401。`/healthz` 仅反映进程存活。恢复旧文件不会解除停用，替换后的令牌要重启才生效。建议先停服再轮换，轮询无法发现两次检查之间已恢复的瞬时变化。已发送的字节无法撤回，已经进入磁盘提交的写入仍需核验结果。
- `--max-graph-bytes N` 控制 v2 数据库打开和提交的逻辑值总量。默认 268435456（256 MiB），使用十进制字节数，范围与[独立命令行](00-overview.md)一致。例 `--max-graph-bytes 536870912` 允许最多 512 MiB。该值仅用于当前进程，需在重启时重新指定。数据库路径不能为空或 `:memory:`。超限库拒绝启动，提交超限整批回滚并返回 HTTP 500、`stage=storage`，无 `statementIndex`。其他存储错误也使用同一响应，客户端不可据此直接重试。磁盘文件大小、进程内存和请求预算独立计算。
- `--listen IP:PORT` 可用端口 0 让系统分配。不在回环地址上监听须显式指定 `--allow-network`，仅用于可信隔离网络，需自行配置加密代理、访问控制与速率限制。
- `--workers` 默认 4，可设 1 至 16。最多同时处理 128 个连接，连接寿命最多 300 秒，读头和读体各限 5 秒。工作槽从接收正文到完成数据库任务，槽满立即拒绝。执行使用阻塞线程，文件库仍只有一位写者。
- 每次请求正文最多 2 MiB，按声明长度和实际到达字节数检查。单条语句按解码后的 UTF-8 字节数计，最多 1 MiB。查询批次共享[默认工作和物化预算](../03-config/01-workspace.md)。成功体最多 8 MiB，整批在提交前编码。任一语句或编码失败，整批回滚。返回 200 前必须已提交。预算不覆盖全部内存，请限制投影、页长和允许访问的客户端。
- `--timeout-ms` 默认 15000，可设 10 至 120000。执行期限从读完正文后起算，包含阻塞任务排队、JSON 解码、执行和编码。任务在各阶段和提交前检查期限。执行超时或任务被丢弃时请求协作取消，在检查点生效。开始提交后不会中断磁盘同步，已提交的请求仍可成功返回，所以响应时间可能超过该期限。Unix 接收 SIGTERM 或 Ctrl+C，Windows 控制台接收 Ctrl+C 或 Ctrl+Break。收到信号后停止接受连接，现有连接有 10 秒退出窗口，运行中的阻塞任务可能更久。若写请求断线、提交阶段错误或响应未到，先重开核验业务主键和实际变更，再决定是否重试。服务没有自动去重或精确一次投递保证。
- [服务进程验证](../../crates/pavodb-server/tests/smoke.py)检查正常退出、数据库重开、提交超限回滚和读写权限。另用 `python3 crates/pavodb-server/tests/http_rotation.py target/debug/pavodb-server` 检查[运行时撤权、未完成请求和重启换钥](../../crates/pavodb-server/tests/http_rotation.py)。Windows 指定 `.exe` 并在共享控制台运行。脚本为子进程创建独立进程组并发送 `CTRL_BREAK_EVENT`。无控制台、无法发送信号或关停超时均应记录为未通过，强制清理进程不计正常退出。
