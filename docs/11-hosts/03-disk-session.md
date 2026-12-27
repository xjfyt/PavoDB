# 按需磁盘会话

> **对应代码** — [命令行](../../crates/pavodb/src/bin/pavo/disk_session.rs) · [回归用例](../../crates/pavodb/tests/disk_session.rs)
> **维护提示** — 修改帧、快照、审计或写入规则时同步客户端与进程验证
> **最后验证** — 2026-12-27

## 一、打开与关闭

`0.1.0-preview.1` 的 `pavo --disk-session DATABASE [--write] [--profile-open] [--statement-cache] [--max-graph-bytes N]` 在同一进程复用一份已建索引的 v2 文件。仅限可信本地目录和可信调用方。不要向网络开放，也不要与其他写者共享目录。

请配套使用同一归档或同一源码提交的客户端与程序。`pavo --version` 只显示包版本。例如 `afc0e15` 和 `abf7782` 都显示 `0.1.0-preview.1`，前者没有 `--statement-cache` 和下述无索引文件的写入预检。

默认只读，按 [RecordReader](../../prototypes/storage/README.md) 打开，不能创建或修复。显式 `--write` 由 [PointWriter](../../prototypes/storage/TRANSACTIONS.md) 独占现有文件。两种模式均在首条请求前完整校验一次实体、端点和索引，失败在标准错误报告并以非零状态退出。旧 v2 缺少索引时，先在关闭的副本上执行 `pavo --indexes rebuild DATABASE`。不切换整图加载。写模式还要求目录不含额外约束，至多 1,024 张表和 1 MiB 表定义。

当前主分支的 `--write` 使用同一个排他锁和文件句柄进行只读预检。正常关闭、可以只读打开的无索引 v2 文件会在写后端启动前被拒绝，内容和修改时间保持不变。中断后的恢复、打开写后端后的审计失败仍可能改变文件。请保留原件，在独立副本上操作。此前版本的差异见[文件与客户端复核](../08-progress/19-integrated-preview.md)。

默认逻辑值容量为 256 MiB。64 位系统可显式增至 4 GiB。打开审计不使用单次请求的步数或解码预算，可能持续数十秒。内存上限须另用操作系统控制。

在两次请求之间关闭标准输入后，等待进程退出。命令行先释放固定快照，再显式关闭写库。关闭失败时向标准错误报告并以非零状态退出，不向标准输出追加回执。Rust 调用方也可在释放快照后调用 `PointWriter::close(self)` 检查结果。仅靠析构无法向调用方报告错误。

[Python](../../tools/python/README.md) 的 `close()` 与 [TypeScript](../../tools/typescript/README.md) 的 `await db.close()` 在空闲时单独使用一次配置的超时，默认 120 秒。先结束请求和分页再关闭。关闭超时会终止子进程并报告 `timeout`，异常退出报告 `transport`。这些关闭错误不改变此前收到的完整成功回执。请按[恢复步骤](../05-maintenance/02-recovery.md)核对文件和数据，避免重复写入。

## 二、逐行交换

标准输入与输出均为无字节序标记的 UTF-8 JSON，每帧以 LF 结束。请求、批次确认、更新项和嵌套参数的每个对象都要求字段名在解开转义后各不重复。重复时返回 `protocol`，不执行该帧。两个客户端对响应也检查重名字段、非有限数和浮点溢出。输入行最多 1 MiB（`limits.frameBytes`），输出行最多 16 MiB（`limits.responseBytes`），均不计 LF。批次编码超限时直接返回 `budget`，不发送半帧或等待确认。可减小 `batchRows` 后从头重试。串行处理，无启动帧。先发 `info` 确认就绪。以下示例包含 `set`，启动会话时须加 `--write`，默认只读模式会拒绝写入。假定表 `V` 有整数主键 `id` 和非索引字段 `score`，节点 1 当前分数为 10。

可先在 Bash 运行[独立命令行示例](00-overview.md)建立含三行 `V` 数据的临时库。回到同一终端执行 `target/debug/pavo --disk-session "$dir/demo.pavo" --write --profile-open`，逐行输入下列请求。写入会将分数改为 11，复跑时请新建示例库。首页的文章图没有 `V` 表。

```jsonl
{"op":"info"}
{"op":"pin"}
{"op":"set","label":"V","field":"score","updates":[{"key":1,"value":11}]}
{"op":"query","query":"MATCH (v:V {id:$id}) RETURN v.score AS score","params":{"id":1},"pinned":true}
{"op":"next"}
{"op":"unpin"}
{"op":"query","query":"MATCH (v:V {id:$id}) RETURN v.score AS score","params":{"id":1}}
{"op":"next"}
```

实际客户端应等上一个回应再发下一帧。每个操作以 `{"type":"done","revision":0}` 或 `{"type":"error","code":"bind","message":"..."}` 结束。额外字段由操作决定。整数按 JSON 数字原样传输，调用方应支持有符号 64 位整数。

- `info` 返回 `format`、`epoch`、`nodes`、`edges`、`logicalBytes`、`writable`、`hasIndexes`、`propertyIndexes`、`openMs`（打开及完整审计合计）、`audits`、`pinnedRevision`（未固定时为 null）及 `limits`。打开后不再次执行全图审计。
- 显式传入 `--statement-cache` 后，`info.statementCache` 报告当前 `entries`、`bytes`，上限 `maxEntries`（16）、`maxBytes`（1 MiB），以及累计 `hits`、`misses`、`evictions`、`skipped`。查询、解释和统计共用[未绑定语法树](../../crates/pavodb/DISK_QUERY.md)，仍按请求选择新旧快照。命中和未命中按查找次数计，即使随后的绑定或消费失败也保留该次计数。`skipped` 只计执行成功但因容量或语句形状而放弃存入的未命中。统计不输出语句内容。默认关闭，响应不含此字段。
- `revision` 是进程内版本，打开从 0 开始。每次实际修改一个或多个节点的成功批次加一。只读或无变化不递增。不能跨重开比较，也不能替代持久提交凭证。
- `pin` 固定当前版本，重复固定报错。`unpin` 释放。固定将延迟旧磁盘页复用，读取后应尽快释放。示例中的两次查询分别返回 10 和 11，对应版本 0 与 1。 [Python 的 `pinned()`](../../tools/python/README.md) 和 [TypeScript 的 `withPinned`](../../tools/typescript/README.md) 会在作用域退出时释放快照。只需已知键的前后值时，可以在同一独占会话内先查再写，避免跨提交固定。释放后文件未必立即缩小。
- `set` 仅在写模式可用。`updates` 每次 1 至 4096 项，按表主键的实际类型给出互异的 `key`。只能更新同一标签下已存在节点的同一个非空、非主键、无索引 INT64 属性，前后 JSON 字节宽度须相同。整批一次同步提交，返回 `changed`（实际变化行数）和 `encodedBytes`。提交前检查失败不公布前缀。若进程异常退出、应答丢失或写入回执不完整，关闭并重开核对目标行，禁止按缺少应答推定未提交。

当 `set` 返回 `code: "storage"` 时，错误帧还包含布尔字段 `commitUnknown`。提交前失败时该值为 `false`，原快照仍可用。进入持久提交后报错或更新快照失败时该值为 `true`，进程发出错误帧后结束会话，即使先前固定过快照也不能继续请求。收到 `true` 或旧版缺少该标记的存储错误时，重开核对整批实际值再决定是否重试。其他操作和其他错误类别不发送该字段。

## 三、批次与错误恢复

`query`、`explain` 和 `profile` 传 `query` 字符串，可选 `params` 对象与 `pinned` 布尔值。默认读最新版本。语句范围见[磁盘 Cypher](../../crates/pavodb/DISK_QUERY.md)。Rust 调用方可用 `DiskQuery::from_reader` 借用已有读取器，审计由调用方负责。

每批输出 `{"type":"batch","columns":["score"],"rows":[[10]]}`。空集也有列头。查询 `batchRows` 默认 256，范围 1 至 4096。解释计划始终一批，列为 `operator`、`detail` 和 `estimatedReads`。每批包括最后一批都必须回复以下之一。

- `{"op":"next"}` 继续下批或接收终态。
- `{"op":"cancel"}` 取消当前读取并接收 `cancelled` 错误。无法中断正在计算的首批、打开审计或同步写入。

[原始 JSON 整数](../10-developer-api/00-overview.md)超界时返回 `protocol`，不执行该帧。`set` 更新值仍须符合 INT64 和等宽规则。

到达 `done` 前全部结果暂定。中途遇到错误须丢弃已收批次。除传输故障或提交结果不明外，错误后可继续发新请求。缺参为 `bind`，只读写入为 `transaction`，不支持的查询形状为 `unsupported`，错误帧和错误应答为 `protocol`。错误应答会被消费，不作为下一请求。

[Python](../../tools/python/README.md) 和 [TypeScript](../../tools/typescript/README.md) 客户端核对首批、每批列序、查询页长及完成帧的快照版本。空批只能作为空结果的唯一一批。提前结束读取也须收到 `cancelled`。违反这些规则会关闭会话并报告传输错误。写回执还须满足变更行数不超过请求数，且仅在实际写入时推进一个版本。写回执异常时按提交结果不明处理。[Python 回归](../../tools/python/test_disk_session.py)和 [TypeScript 回归](../../tools/typescript/disk.test.ts)用本地子进程模拟中途断开与错误帧。

`query`、`explain`、`profile` 和 `set` 各可设 `steps` 与 `bytes`，默认 200 万步和 128 MiB 累计计费字节。超限返回 `budget`。同一操作内跨批共享计数，下一个请求重新计费。预算无法限制缓冲区实际分配、标准输出阻塞、固定快照的磁盘增长或操作系统缓存。

### 1、实际读取和等待时间

`profile` 与 `query` 接受相同的参数并执行同一条只读查询，另可设布尔值 `timing`。`explain` 仍只给估计。下面的交换适用于三行以上的示例表，每次读取一页后再确认。第二次请求使用同一进程。

```jsonl
{"op":"profile","query":"MATCH (v:V) RETURN v.id AS id","batchRows":1,"timing":true}
{"op":"next"}
{"op":"cancel"}
{"op":"profile","query":"MATCH (v:V {id:$id}) RETURN v.score AS score","params":{"id":1}}
{"op":"next"}
```

第一条查询得到两批临时结果，随后是 `code=cancelled` 且 `profile.complete=false` 的错误。必须丢弃这两批。第二条查询成功时，最后的 `done` 带该次读取的 `revision` 和 `profile.complete=true`。失败后仍可读取统计，无法识别的请求和传输中断可能没有终帧或统计。帧超出上限时，回调计数可能包含最后一批未发出的行。

[统计字段](../../crates/pavodb/DISK_QUERY.md)与 Rust 一致。`timing=true` 时，`consumerNs` 包括输出和等待每次确认的时间，`firstRowNs` 是产出首行的时刻，观察时请另计传输时间。启动参数 `--profile-open` 仅控制 `info` 附带首次打开的 [`openAudit`](../../prototypes/storage/INDEX.md)，不改变每条请求的统计开关。提交后再次查询 `info` 也不会重新审计。可用[离线报告](../../tools/bench/profile-report.md)核对完成状态和访问次数。

## 四、Linux 批写空间不足演练

[演练程序](../../tools/python/check_disk_space.py)逐一验证 CLI 原始回执、Python 和 [TypeScript 客户端](../../tools/typescript/disk_space.ts)。每次在新库建立 1024 个节点，先固定快照，再耗尽专用内存盘的可用空间，尝试一次等宽整数批写。检查系统错误 28、提交状态不明和会话关闭。释放填充文件后，重开逐键核对。只接受全旧或全新，只有全旧才重试，最后再次重开确认。存储错误的诊断文本只用于本次故障确认，应用判断以提交状态字段为准。

这是单独运行的演练。使用 Linux、Python 3.9 以上、Node.js 24 和本机编译的 `pavo`。在允许私有挂载命名空间的测试机上，以普通用户在仓库根目录运行。下例仅用特权建立临时挂载，实际测试切回原用户。挂载随命名空间退出而释放。不要指定现有数据目录。

```bash
(
  set -eu
  test "$(id -u)" -ne 0
  cli=$(realpath target/release/pavo)
  probe=$(realpath tools/python/check_disk_space.py)
  py=$(command -v python3)
  node=$(command -v node)
  work=$(mktemp -d /var/tmp/pavo-session.XXXXXXXXXX)
  trap 'rmdir -- "$work"' EXIT
  sudo unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o "size=24m,uid=$1,gid=$2,mode=0700,nosuid,nodev,noexec" pavo-session-enospc "$4"
    cd "$4"
    exec runuser -u "$3" -- env PATH="$5:/usr/bin:/bin" TMPDIR="$4" "$6" -B "$7" --cli "$8"
  ' _ "$(id -u)" "$(id -g)" "$(id -un)" "$work" "$(dirname "$node")" "$py" "$probe" "$cli"
)
```

启动时检查测试用户、目录所有者和权限、空目录、挂载类型、来源名称及 24 MiB 容量。CLI 和 TypeScript 子进程必须在 30 秒内返回完整的固定快照回执，分段到达也共用同一时限。[普通单元测试](../../tools/python/test_disk_space.py)只验证保护条件和回执读取，不会写满任何卷。该场景覆盖限定容量的内存文件系统，未模拟设备掉电。
