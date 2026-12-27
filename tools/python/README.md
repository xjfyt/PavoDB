# Python 本地客户端

> **对应代码** — [客户端](pavodb.py)、[快照参数测试](test_inspect_disk.py)、[GraphRAG 示例](graphrag.py)、[集成用例](test_pavodb.py)、[多批预览测试](test_import_series.py)、[磁盘分页与提交故障用例](test_disk_session.py)和[超时测试](test_watchdog.py)
> **维护提示** — 修改进程协议、事务、错误或过程参数时更新
> **最后验证** — 2026-12-27

## 一、启动与接入

Python 3.9+ 标准库即可使用。先从仓库根目录构建与客户端匹配的 [JSONL 运行器](../../prototypes/runner/README.md)。每个会话打开一个可信的本机子进程，默认使用内存图。以下命令用合成数据建图并检索主题、两篇文章与各自的证据，退出即丢弃数据。

```bash
cargo build --locked -p pavodb-runner -p pavodb
export PAVO_RUNNER="$PWD/target/debug/pavo-runner"
export PYTHONPATH="$PWD/tools/python${PYTHONPATH:+:$PYTHONPATH}"
python3 tools/python/graphrag.py --query 树冠覆盖
```

从其他项目使用时，把本仓库的 `tools/python` 目录加入该项目的 Python 导入路径。通过 `runner=` 参数指定可信可执行文件，或在进程环境设置 `PAVO_RUNNER`。项目尚未发布 PyPI 包。

```python
from pavodb import Session

with Session() as db:
    with db.transaction(read_only=False):
        db.query("CREATE NODE TABLE Paper(id INT64, title STRING, PRIMARY KEY(id))")
        insert = db.prepare("CREATE (:Paper {id:$id, title:$title})")
        insert.query({"id": 7, "title": "城市树木调查"})
    result = db.query("MATCH (p:Paper) RETURN p.title AS title")
    print(result.columns, result.rows)
    print(list(db.call("algo.pagerank", {"topK": 1}).records()))
```

## 二、查询和检索

- `Session.query(query, params, page_size=256)` 和 `Prepared.query(params, page_size=256)` 返回物化的 `Result`。保留列名、顺序、空值和重复行。列名互异时可迭代 `records()`。所有传输分页自动取完，分页不能降低引擎物化成本。
- 参数使用字符串键和 JSON 值，整数限有符号 64 位，浮点数须有限。文本、向量和文档内容均通过参数传入。过程名只接受两段 ASCII 标识符。调用 `db.call("rag.context", options)` 等同于 `CALL rag.context($options) RETURN *`，客户端负责包装 `options`。
- 示例的 `ingest` 在新图中用 `UNWIND` 一次写入一批文档、主题与证据，检查建立的边数是否匹配输入。任一端点缺失即回滚整批。检索从主题出发，设置 `directed: false` 沿入边查找来源。返回的证据和片段可供上层构造回答，示例不调用模型。内部节点身份只用于当前图，外部数据关联保留业务键。

## 三、事务和故障

对普通会话和按需会话，响应中每个 JSON 对象的字段名必须唯一。解开转义后同名也算重复。客户端拒绝带字节序标记的帧、非有限数和浮点溢出。收到此类响应会关闭会话。发送写事务提交或 `set` 后若回执无效，按提交状态未知处理。

- `Session(path)` 要求已有普通文件。`Session(path, create=True)` 用于新建文件，发现同名文件即拒绝。存在性检查不能替代独占目录。仅操作可信本地路径和可丢弃副本。默认打开文件仍需要可写权限、独占锁并可能执行恢复。调试已关闭的磁盘库时使用 `Session(path, read_only=True)`，显式请求只读文件句柄并禁止写事务。只读文件模式不能与新建或内存库组合。
- 文件库可用 `Session(path, max_graph_bytes=64 * 1024**2)` 将本次 v2 打开和提交的逻辑容量限制为 64 MiB。填写正整数，最多 4 GiB，32 位运行器最多 256 MiB。内存图不接受此选项。省略或传入 `None` 时不发送 `maxGraphBytes`，沿用运行器默认值 256 MiB。v1 仍只读且上限为 64 MiB。
- 容量统计目录、节点和关系的 JSON 值字节总数，单条值仍限 8 MiB。文件总大小和进程内存另计。上限不会写入文件，扩大容量后重开需指定足够的上限。超限会在打开或提交时返回 `storage`。提交出错后会话关闭，重新打开核对已提交记录。
- 默认每次查询独立使用只读事务。用 `with db.transaction():` 固定读快照。写入须显式指定 `read_only=False`。正常退出提交，异常退出回滚。在块内捕获失败查询后仍需退出事务，不能提交此前的写入。不可嵌套、跨线程或跨进程共享会话。关闭会话释放句柄和文件锁。
- `PavoError.stage` 保留运行器的错误阶段。单次请求传输默认限时 30 秒，可用 `Session(timeout=...)` 调整。超时或协议失步后终止子进程，分别报告 `timeout` 或 `transport`。超时按单次 JSONL 往返计，包含分页的完整查询可多次往返。
- `Session` 与 `DiskSession` 各自复用一个计时线程。每次请求在写入管道前重设期限，读完本次应答即解除计时，等候用户处理分页期间不计时。请用 `with` 或显式 `close()` 及时回收线程、子进程和文件锁。
- 普通事务的 `commit` 应答丢失或超时后，会话关闭。只读事务（含默认查询）的 `PavoError.commit_unknown` 为 `False`，无需核对写入。写事务的该标记为 `True`，须重开并按业务键核实结果，再决定是否重试。普通运行器没有逐次提交状态字段，写事务在提交时收到 `storage` 错误也按结果不明处理。内核在写入前拒绝改动导入收据时，错误阶段为 `import`，标记为 `False`。磁盘批写的判定见下文。
- 运行器每连接最多 64 个预编译句柄，请求行最多 4 MiB，单次查询的整体编码结果最多 16 MiB。大批写入请在事务内拆分参数列表复用同一预编译语句。

## 四、集中验证

完成工作区构建后从仓库根目录执行。测试默认使用 `target/debug/pavo-runner`，Windows 加 `.exe`，也可设置 `PAVO_RUNNER` 覆盖。多批预览测试还使用同目录的 `pavo`，可以设置 `PAVO_CLI` 指向其他构建。只使用内存图和临时文件。超时、响应编号错误和提交应答丢失用例通过 `rustc` 临时编译[故障测试程序](../acceptance/fixtures/fault_runner.rs)。运行客户端本身无需编译器。

```bash
python3 -m unittest discover -s tools/python
```

分页性能可用同一 release 运行器和两个内存会话对照。各预编译 `UNWIND $ids AS x RETURN x`，参数为 `{"ids": list(range(4096))}`。每种页长各预热一次，再交替测量 11 轮完整 `Prepared.query`，每轮核对列和行序。2026-12-26 在 Windows 11、Python 3.13.7 的单机对照中，复用计时线程后，默认每页 256 行的中位耗时从 12.50 毫秒降至 7.28 毫秒，每页 8 行从 166.02 毫秒降至 35.53 毫秒。该结果仅反映本机的分页开销。

可选在隔离环境安装 NetworkX 3.7，复查 24 张小图的 13 个过程。比较有向图的出向距离、中心性和分量、无向简单图的核与三角形、保留反向边的多重图的生成森林总权重及给定 Louvain 划分的模块度。运行客户端和示例无需安装 NetworkX。

```bash
python3 tools/python/compare_networkx.py --runner target/debug/pavo-runner
```

## 五、按需访问与本地查看

在仓库根目录的 Bash 中，先按[独立命令行示例](../../docs/11-hosts/00-overview.md)用 `target/debug/pavo` 在临时目录创建含三行 `V` 的图。留在同一个终端，执行 `export PAVO_DEMO="$dir/demo.pavo"`。保留第一节的 `PYTHONPATH`。使用解压包时将导入路径改为包内的 `clients/python`，程序改为 `bin/pavo`，数据库仍需先创建。

请使用同一归档或同一源码提交的客户端和 `pavo`，`pavo --version` 只显示包版本。会话要求已有索引的 v2 文件。默认只读，`write=True` 仅启用受限批写。会话和正在迭代的分页只能由打开它的线程使用。每次请求默认超时 120 秒，包括首次审计。请求超时或断连后关闭子进程，写操作先重开核对结果再决定是否重放。

请先结束分页，再退出 `with` 或调用 `close()`。空闲的 `DiskSession` 会关闭子进程的标准输入，另给完整的 `timeout` 秒等待它退出。超时会终止并回收子进程，报告 `timeout`。非零退出码报告 `transport`。这些关闭错误不改变已收到的写回执，`commit_unknown` 为 `False`。如果 `with` 块内已有异常，仍尝试正常关闭并保留原异常。重复关闭不会重试或再次报错。分页期间直接关闭或让垃圾回收代为清理时只做短暂等待。

```python
import os
from pavodb import DiskSession
with DiskSession(os.environ["PAVO_DEMO"], cli="target/debug/pavo") as db:
    print(db.info())
    with db.pages("MATCH (v:V) RETURN v.id", page_size=32) as pages:
        for page in pages:
            print(page.rows)
            break  # 离开上下文时取消后续批次
```

`query` 收齐所有批次并核对结束帧后才返回。用 `pages` 逐批读取时，正常迭代结束前的行都是暂定结果。中途报错请丢弃已收批次。查询每页 1 至 4096 行，空集保留一批列头。`explain=True` 始终单批返回计划，计划行数可以超过指定页长。页长参数仍须为 1 至 4096。

分页必须保持列名和顺序，结束帧的版本须匹配所读快照。缺少首批、列变化、批次越界、版本不符或提前退出时未收到有效取消确认，客户端报 `transport` 并关闭会话。请求超时仍报 `timeout`。正常取消和明确的 `budget` 错误后可以继续查询。

写会话可用 `pin()`、`set("V", "score", [{"key": 1, "value": 42}])`、`query(..., pinned=True)` 和 `unpin()` 核对前后值。快照只在当前进程有效。写回执的变更数不得超过输入数，有实际变更时版本加一，无变化时版本保持不变。回执违反这些规则时按提交结果不明处理。

只比较已知键的前后值时，在同一独占写会话先读旧值、写一批、再读新值即可。若提交后还要查询旧版，可用 `pinned()`。下例会修改临时示例库。请用节点 1 分数仍为 10 的独立副本，预期输出版本 0、旧值 10 和新值 11。

```python
import os
from pavodb import DiskSession

query = "MATCH (v:V {id:$id}) RETURN v.score"
with DiskSession(os.environ["PAVO_DEMO"], cli="target/debug/pavo", write=True) as db:
    with db.pinned() as revision:
        db.set("V", "score", [{"key": 1, "value": 11}])
        old = db.query(query, {"id": 1}, pinned=True)
    current = db.query(query, {"id": 1})
    print(revision, old.rows, current.rows)
```

退出内层 `with` 时自动释放快照，包括业务代码抛错的情况。读取旧值要显式传 `pinned=True`，先结束所有分页再退出。已有固定快照时不能进入作用域，作用域内禁止嵌套或手动固定、释放。固定会延迟旧页复用，释放不保证立即缩小文件。每次 `set` 独立提交，退出作用域不会撤销写入。若释放失败，会话关闭并保留原异常。没有原异常时报告释放错误。

`DiskSession.set` 失败时检查 `PavoError.commit_unknown`。为真表示写入可能已落盘，客户端已关闭会话。请重开文件，按主键核对整批实际值，再决定是否重试。提交阶段出错、提交后刷新快照失败、超时或应答丢失都按此处理。旧版 [CLI](../../docs/11-hosts/03-disk-session.md) 的 `set` 存储错误缺少 `commitUnknown` 时也按结果不明处理。明确标记为 `false` 的提交前存储错误及参数或权限拒绝允许继续使用会话。

对重复读取，可用 `statement_cache=True` 启用[按需语句缓存](../../docs/11-hosts/03-disk-session.md)，默认关闭。CLI 在本次会话内按完整语句文本复用语法树。文本和字面量可能保留到淘汰或关闭，请将敏感值放入参数。每次按实际参数与快照重新绑定，查询、计划和执行统计共用缓存，结果仍逐次生成。开启后，`db.info()["statementCache"]` 提供条目数、计费字节、两项上限及累计命中、未命中、淘汰、跳过次数。响应缺少必要统计、容量越界或计数回退时报告 `transport` 并关闭会话。

### 1、在同一次读取中收集统计

使用配套的 [CLI](../../docs/11-hosts/03-disk-session.md)。`profile_open=True` 在 `info()` 中保留首次完整审计的 `openAudit`。`profile()` 只执行一次，返回 `ProfiledResult`，除列和行外还带快照修订和执行统计。默认只计数。`timing=True` 增加首行、末行、总耗时及消费耗时，单位为纳秒。消费时间包含在总耗时内。空集的首末行时间为 `None`。

```python
import os
from pavodb import DiskSession

with DiskSession(os.environ["PAVO_DEMO"], cli="target/debug/pavo", profile_open=True, statement_cache=True) as db:
    print(db.info()["openAudit"])
    point = "MATCH (v:V {id:$id}) RETURN v.id"
    print(db.query(point, {"id": 2}).rows)  # [[2]]
    result = db.profile(point, {"id": 1}, timing=True)
    print(db.info()["statementCache"]["hits"])  # 1
    print(result.revision, result.rows, result.profile["operators"])  # 0, [[1]], 计划与实耗
    with db.pages("MATCH (v:V) RETURN v.id", page_size=1, on_profile=print) as pages:
        for i, page in enumerate(pages):
            if i == 1:
                break
```

分页时提供 `on_profile(report, revision)` 即开启统计。`pages` 或 `query` 启用 `timing=True` 时须同时提供 `on_profile`。逐页消费以及等待下一次迭代的时间计入 `consumerNs`。退出上下文后，回调只接收已核对的终帧。正常完成时 `report["complete"]` 为真。提前取消或执行失败时为假，修订为 `None`，需要丢弃暂存行。执行出错时可查 `PavoError.profile`，未收到有效报告时为 `None`。缺少必要统计、完成行数或页数与实收不符、计时矛盾均按传输失败处理。统计与 `explain=True` 互斥。

### 2、跨客户端对照与快照

[客户端对照](check_disk_clients.py)使用合成目录和 Node 24，逐项核对查询、计划、参数、分页、第二页取消、执行统计、语法树复用、写后读与错误恢复。另取两份副本，分别在 Python 和 TypeScript 中让真实命令行先处理双行写请求，再向客户端解码器交付空帧。一次请求的第二个键不存在，另一次两行均可更新。两端都须将状态记作未知并停用原连接，重开分别读到全部旧值与全部新值。写进程在尚未读取回执时被中断的结果另见[恢复演练](../../docs/05-maintenance/02-recovery.md)。

下列[查看器](inspect_disk.py)把查询文本、结果和可折叠执行计划保存在本地 HTML，默认截取前 100 行。文件包含真实数据，保留在可信目录中。Windows 给程序名加 `.exe`。

`--params` 省略时传入空对象。使用时须为 JSON 对象，允许参数值为 `null`。参数名按解开转义后的文本逐层核对，拒绝同名字段。例如 `{"id":1,"\u0069d":2}` 会在启动进程前报错，退出码为 2，不生成 HTML。下例查询第二行，结果为 `20`。

```bash
python3 tools/python/check_disk_clients.py --cli target/debug/pavo
python3 tools/python/inspect_disk.py "$PAVO_DEMO" --cli target/debug/pavo \
  --query 'MATCH (v:V {id:$id}) RETURN v.score' --params '{"id":2}' --output "$dir/snapshot.html"
```

## 六、在同一份快照上试算多批

按[多批预览示例](../../docs/11-hosts/00-overview.md#6在同一份快照上试算多批)准备现有的 `demo.pavo` 和 `series.json`。用 `cli` 指定可信的 `pavo` 路径，Windows 加 `.exe`。省略 `cli` 时读取环境变量 `PAVO_CLI`。

```python
from pavodb import preview_import_series

report = preview_import_series("demo.pavo", "crm", "series.json", cli="target/debug/pavo")
print(report["position"], report["projectedPosition"])  # 0 2
for batch in report["batches"]:
    print(batch["sequence"], batch["status"], batch["rejections"])
```

函数通过 `--import-series-preview` 只读打开整库，不创建数据库或临时输入文件。客户端和命令行分别读取输入，调用期间请保持文件不变。输入上限为 4 MiB，包含 1 至 64 批。每批最多 4,096 行，总计最多 65,536 行。用 `max_graph_bytes`、`max_open_records` 限制开库，用 `query_steps`、`query_bytes` 限制全部批次共享的预算。`timeout` 单位为秒，默认 120。

返回完整报告，序号与位置为 Python 整数。只有 `ready` 推进预计位置。`duplicate` 与 `rejected` 均保留在原位置，即使用同一序号修正成功，也能查到之前的拒绝原因。预览不会提交数据。文件缺失抛出 `FileNotFoundError`。预算耗尽、超时或报告不完整等错误抛出 `PavoError`，不返回部分结果。客户端收齐可信 CLI 的输出后，按 16 MiB 的上限检查整行报告。该值不限制子进程或客户端的峰值内存。
