# A10 合成负载与进程恢复

> **对应代码** — [基础负载与进程协议](bench.py) · [内核对照](engine.py) · [提交中断探针](commit_crash.py)
> **维护提示** — 同步维护 JSONL 协议、图生成、文件头与测量边界
> **最后验证** — 2026-12-27

## 一、集中验证入口

从仓库根目录使用 Python 3.9+ 和已构建的 JSONL 可执行文件。只传可信的直接子进程。每例自建临时目录，命令行不接受数据库路径。子进程的标准错误流丢弃，请从返回帧查看错误阶段。测试报告可能含环境信息，分享前请脱敏。

```bash
python3 -m unittest discover -s tools/bench
mkdir -p artifacts
python3 tools/bench/bench.py --runner target/debug/pavo-runner --smoke --report artifacts/b-smoke.json
python3 tools/bench/bench.py --runner target/debug/pavo-relate --smoke --report artifacts/a-smoke.json
```

默认执行全部。单独执行用 `--suite faults` 或 `--suite bench`。标准输出为 JSON，`--report` 另存到新文件。退出 0 表示全部所选场景成功，退出 1 表示至少一项未通过，参数错误退出 2。报告区分失败、未支持、超时、提前退出和工具错误。单例遇到错误立即停止，保留已完成的测量，其余场景独立执行。脚本单测只覆盖驱动和参考答案。

## 二、故障点与恢复判据

每个事务场景先提交节点 0，再在显式事务中新建节点 1 及边 0 → 1。确认事务内可见的节点和双向邻接后触发故障，由全新进程打开同一文件复核。

| 场景 | 操作及要求 |
|---|---|
| C28 | 调用 cancel。原进程必须能开始新事务且只见节点 0，重开后亦同 |
| preCommitKill | 发送 commit 前强制终止，重开只见节点 0 |
| C29 | 收到 commit 成功响应后立即强制终止，重开仍能查询两个节点和双向邻接 |
| C30 | 先确认空路径可正常打开。再打开带 PavoDB 文件头及未知版本号的合成文件，要求在 storage 阶段拒绝 |
| unknownMagic | 改用无关的文件头，要求相同。两例都检查字节、修改时间、文件标识及残留文件 |

C30 的版本号为小端无符号 64 位最大值，文件头以存储模块为准。进程终止不能证明断电安全。基础脚本没有在发出提交与确认之间主动中断进程。该窗口另由第四节采样。磁盘满、运行中异步取消和任意文件原生兼容仍未验证。

## 三、负载与指标

`--smoke` 默认建 12 个节点和 32 条边，每批 8 行，每类预热 2 次并测 5 次。常规默认 100 点、1,000 边，每批 100 行，预热 20 次并测 1,000 次。通过 `--nodes`、`--edges`、`--batch`、`--warmup`、`--samples` 覆盖。图最多 10 万点、100 万边。先用小规模估计成本。默认每帧 1 MiB、每个请求 10 秒、全套请求 120 秒，时间可用 `--timeout`、`--budget` 调整，进程回收另计。

- `--seed 42` 为默认值。图固定包含孤点、自环和平行边。默认 `--shape uniform` 均匀分布，`--shape skew` 对起点抽样值取三次方制造长尾。记录生成顺序的摘要、规模和最大出度。
- 导入用参数化逐行请求，按批提交。重开后核对总数、点查、一跳和两跳结果的整数多重集，保留重复路径。查询根节点要求有出边且参考展开总访问量不超过 1 万条，孤点另验。未限制候选内部扫描量。
- 时延含 JSONL 编解码、管道与线程调度。首开和重开含进程启动。分位数采用最近秩。Linux 与 macOS 记录子进程资源统计的最大常驻集指标，无硬内存上限。工作区锁文件和传入二进制分别摘要，不能据此证明构建来源。
- 只有相同规模、工作负载、事务持久性和构建条件下才可横向比较。冒烟结果只用于判断能否继续测量。大图、编译开销、写放大及平台验收另行记录。

单独评估更新一行的内存成本时，在 macOS 或具有兼容 `ps` 的主机运行 `python3 tools/bench/single_update.py --runner target/debug/pavo-runner`。脚本为 6000 个节点分别写入 4096 字节文本，关闭重开后开启事务。用 `ps -o rss=` 记录修改一行前、修改后两次子进程常驻内存，单位由 KiB 换算成字节，再核对事务内视图和回滚。数值受分配器、系统压力和采样时机影响，不代表峰值、分配量或提交耗时。

## 四、提交请求与确认之间的进程中断

只对 PavoDB v2 运行器生成的临时库进行压力验证。每个样本使用独立目录，测试结束时自动清理。复核时选用新的报告文件。

```bash
python3 tools/bench/commit_crash.py --runner target/debug/pavo-runner --report artifacts/commit-crash.json
python3 tools/bench/commit_crash.py --runner target/debug/pavo-runner --nodes 2048 --rounds 3 --delays-ms 0 2 8 32 128 --budget 300
```

每轮默认 7 个样本。先提交带自环和另一条边的两节点图，再显式开启事务，删除一个节点及关联边、更新保留节点、追加 1024 个节点和 1024 条带标记的链式边。在事务内确认新图完整后，按下表选择终止时机。

| `trigger` | 确认状态与恢复要求 |
|---|---|
| `before` | 未发出提交，必须恢复旧图 |
| 整数毫秒 | 驱动刷新提交请求后延迟终止进程，默认依次用 0、1、5、20、80。终止后读完响应管道，完整成功帧 `ack` 必须恢复新图。无帧 `missing` 或残帧 `partial` 允许完整旧图或完整新图。完整错误帧或协议异常判失败 |
| `ack` | 已收到成功响应，必须恢复新图 |

新进程以读写模式打开已有文件，核对所有节点的键值和属性、按主键逐个查询的结果、正反向边与边标记的多重集。恢复后再插入一个全新节点和一条边，提交后关闭。第三个进程只读重开，核对追加后的完整图。任何混合状态、漏写或重开失败均判失败。

- `--nodes` 取 16–4096，`--rounds` 取 1–12。每轮最多 16 个延迟值，每个 0–1000 毫秒。单请求 `--timeout` 默认 15 秒，整套 `--budget` 默认 120 秒，进程清理另计。
- `flushToKillRequestMs` 记录父进程从刷新请求到发起强制终止的实际间隔，含调度误差。刷新与终止请求均使用同一高精度计时器（`perf_counter_ns`）。独立的总时限沿用单调时钟，避免 Windows 上低分辨率的时限时钟把 1 毫秒测成零。无法据此证明引擎读到了请求、进入了特定提交步骤或模拟了断电。
- `unconfirmed` 统计通过的未确认样本恢复成旧图或新图的次数。任一失败即 `fail`。若所有延迟样本都有确认，整套标为 `inconclusive`，可增加节点数并缩短延迟。两种情况都返回 1。全部通过且至少一次未收到完整确认才返回 0。

## 五、内核版本对照

以同一 Rust 工具链、相同特性各自构建 Release JSONL 运行器。从仓库根目录执行。使用归档目录隔离基线，不切换当前分支。`--baseline` 可省略，单独测候选时没有比值。

```bash
base=$(mktemp -d)
git archive dabc6bb | tar -x -C "$base"
(cd "$base" && cargo build --release --locked -p pavodb-runner)
cargo build --release --locked -p pavodb-runner -p pavodb -p pavodb-ffi -p pavodb-server
python3 tools/bench/v2_roundtrip.py --baseline "$base/target/release/pavo-runner" \
  --runner target/release/pavo-runner
mkdir -p artifacts
python3 tools/bench/engine.py --baseline "$base/target/release/pavo-runner" \
  --runner target/release/pavo-runner --rounds 4 --samples 12 --report artifacts/engine.json
```

- [社区问题回归](review.py)可独立运行 `python3 tools/bench/review.py --baseline "$base/target/release/pavo-runner" --runner target/release/pavo-runner`。本轮基线为 `dabc6bb`。每侧建立 128 个含 16 KiB 文本的节点和一个自环，按未投影键选一行，校验末行标记。另测 8192 跳 WALK、聚合再展开和 MERGE 两个分支。基线拒绝的语句记录错误阶段，候选拒绝或任一侧返回错误行会导致失败。每项预热一次，宽列与遍历分别采集 31 次与 7 次，另外两项只校验功能。可追加 `--paired`，用两个常驻进程对同一批随机起点逐对交替查询，预热一对后比较 4000 对一跳查询，逐次验证邻居多重集。
- [v2 跨构建验证](v2_roundtrip.py)在临时目录用基线建库，候选执行回滚与增删改，再让两个进程逐一只读重开，检查身份、重边、自环和文件摘要。仅适用于同为 PavoDB v2 的可信构建。以未支持索引的 `964e799` 为基线并附加 `--cli target/release/pavo`，可验证[旧写者使索引失效及新版重建](../../prototypes/storage/INDEX.md)。
- 默认 2000 点、10000 边、均匀随机种子 42，含自环、平行边及孤点。每轮交替先后顺序，每个进程使用独立临时目录。建表单独提交，装载通过每批 512 条的参数化 UNWIND 与 MATCH 创建关系，在同一写事务完成。`bulkLoad` 含提交，`bulkCommit` 只计该次提交。此项没有调用 Rust 直接导入接口。
- 每种读查询预热一次。`--lookups` 控制点查、一跳、两跳采样，`--samples` 控制属性扫描、节点与边计数、双键 Top 20、单行属性更新采样。查询和更新计时包括 JSONL 传输和解码。`updateTxn` 从开始事务到写入并提交，`updateCommit` 单独计提交。`reopen` 含新进程启动与索引重建。
- 校验完整边多重集、排序、按主键点查、邻接与两跳、变更后读及最终只读重开。两侧全部通过才给出 `baselineOverCandidateP50`，大于 1 表示此次候选中位时延更低。热计数可能复用首轮生成的快照直方图。结果包含二进制与合成图摘要，不能代表生产并发、冷启动、其他引擎或其他平台。

## 六、按需读取与访问计划复验

沿用上一节的独立构建方式，将基线提交改为 `6cd6943`。使用与候选相同的工具链和默认特性。

```bash
python3 tools/bench/planning.py --baseline "$base/target/release/pavo-runner" --runner target/release/pavo-runner
python3 tools/bench/on_demand.py --cli target/release/pavo --large
```

- [访问计划](planning.py)对比阈值计数、排序取前 20 条和指定右端主键的一跳查询。每组两个独立文件，每轮交换基线与候选的顺序。输出包含 SHA-256、原始时间和中位数，先核对独立预期，再计入样本。
- [文件容量](on_demand.py)默认使用 12 个 1 MiB 文本，`--large` 在 64 位构建使用 260 个，至少预留 1168 MiB 临时磁盘空间，并为全量重开预留内存。额外创建两条从首节点到末节点的平行边。按需读取与完整重开对照计数、按主键返回大文本、单跳返回重复目标。两端使用同一个文件，分别运行独立子进程。macOS 另采集最大驻留内存。其他系统需单独采集内存。报告保留 CLI 摘要、规模、持久化索引是否可用、查询字节预算和观测结果，不保留数据库。
- `tail` 通过 `--records` 定位最后一条记录。`diskCount` / `fullCount` 对比同一条 `count(*)`，`diskTail` / `full` 对比相同主键参数查出的 ID 和 1 MiB 文本。每项均检查列、行数、类型和值。`disk` 组通过 [`--disk-query`](../../docs/11-hosts/00-overview.md) 显式指定 512 MiB 累计查询字节预算，`full` 组通过 `--read-only` 完整重开。时间包含启动、重开、执行和输出，每项只测一次，不用于评估稳态吞吐。

## 七、关系导入对照

[合成示例](../../crates/pavodb/examples/import_edges.rs)仅计时内存库的 `import_batch` 调用。先建 4097 个节点，分别预览 4096 条链、出星、入星，再提交出星并预览已有的两条和全部关系。另在 5 万节点上预先写一条收据，预览追加 4095 和 4096 条链边，最后提交满批。每个阶段独立核对状态、插入数、未变数、拒绝列表和来源位置。既有关系没有提供属性，不计为改值测试。计时不含建图、构造输入、进程启动或磁盘同步。

比较时使用同一示例与编译器，在不含示例的旧版本上只加测量入口。以下命令用于有 Git 历史的本地开发环境。Windows 用 `.exe` 文件名。先保留两份可执行文件，再运行[交替驱动](import_edges.py)。

```bash
set -eu
out=$(mktemp -d)
example=crates/pavodb/examples/import_edges.rs
git worktree add --detach "$out/base" d52f1c0
cp "$example" "$out/base/$example"
(cd "$out/base" && CARGO_TARGET_DIR="$out/old" CARGO_BUILD_BUILD_DIR="$out/old" cargo build --release --locked -p pavodb --example import_edges)
cp "$out/old/release/examples/import_edges" "$out/before"
CARGO_TARGET_DIR="$out/new" CARGO_BUILD_BUILD_DIR="$out/new" cargo build --release --locked -p pavodb --example import_edges
cp "$out/new/release/examples/import_edges" "$out/after"
python3 tools/bench/import_edges.py --baseline "$out/before" --candidate "$out/after" --rounds 16 --report "$out/import.json"
cmp "$example" "$out/base/$example"
rm "$out/base/$example"
git worktree remove "$out/base"
```

每个程序先预热一次，再交替以旧版或新版开头，每次启动新进程。轮数须为不小于 2 的偶数。报告写入新文件，包含平台、二进制摘要、逐轮纳秒数、中位数及新版除以旧版的比值。比值小于 1 表示本次样本耗时更短。任一形状缺失、行数或位置不符、二进制在测量中发生变化均失败。对照不设硬性耗时阈值，不与按需磁盘会话的打开耗时合并。

## 八、跨版本构建和重开检索索引

[比较驱动](compare_index.py)使用本地 Git 中两个可信的提交。需要带 `tarfile.data_filter` 的 Python、Git 和两版已缓存的锁定依赖。`--baseline` 和 `--candidate` 接收提交摘要或 `HEAD`，仅构建已提交内容。[共享构建步骤](revision_probe.py)先核对 Git 归档中的提交号，解开两份源码，分别设置空的 Cargo 目标和构建目录，离线编译默认特性的 `pavodb` 库，再用同一份[独立程序](index_probe.rs)和同版 Rust 链接。报告须为新路径。只在临时目录创建合成库及派生文件。

```bash
python3 -m unittest discover -s tools/bench -p test_compare_index.py
python3 tools/bench/compare_index.py --baseline d58983b --candidate HEAD --pairs 4 --report index-ab.json
```

测量采用 112、1,120、4,480 份文档，每份有标题和 16 维向量。文档按固定种子生成，部分重复基向量产生同分，查询使用独立种子。每档旧版与候选交替先后，`--pairs` 接受 2 至 16 的偶数。每次在同一只读事务中先构建并保存一次，再计时构建五次。48 组查询每组分别执行 `ef=16/64/256` 的向量检索、词法检索、`ef=64` 混合检索，均取前十。第一轮保存全部结果，后三轮计时且必须逐行一致。四对运行时，每版每档有 20 个构建和每种检索 576 个计时样本。报告保留纳秒序列、中位数和按升序取第 ⌈0.95n⌉ 项的 p95。

每档全部索引文件必须同长且 SHA-256 相同，再双向重开对方最后一次保存的文件。读回、各次预热和所有计时轮都要核对节点、次序及各路得分。重开不计入查询时延。报告另记驱动、构建脚本与 Rust 源码的 SHA-256，分别记录两端的库、程序、编译器和提交身份。为了让锁文件的摘要可跨系统复核，归档命令仅在该次调用中设置 `core.autocrlf=false` 和 `core.eol=lf`，不修改用户的 Git 配置。此项核对两版行为是否相同，近邻遗漏另用[授权范围内的精确检索](../../docs/04-modules/12-knowledge-search.md)评估。

## 九、常驻会话的语句准备和分页

[查询对照](compare_queries.py)与上一节共用隔离构建。两次提交都要有 `Budget::metered` 和 `Session::run_with_budget`，本轮从 `439673d` 起验证。只比较本地可信提交，不会取远程代码。每个模式、每个版本、每一对都启动独立进程，先后顺序按 AB、BA 交替。`--pairs` 取 2 至 16 的偶数。

```bash
python3 -m unittest discover -s tools/bench -p test_compare_queries.py
python3 tools/bench/compare_queries.py --baseline 439673d --candidate HEAD --pairs 6 --report reads-ab.json
```

[独立程序](query_probe.rs)只用合成内存库。先验证直接执行与预备语句的列和结果，再预热表中每轮次数的八分之一。每个进程各测八轮，轮换起点并交替正反顺序，测量以后再核对结果。

| 模式 | 每轮各例调用数 | 计时内容 |
|---|---|---|
| `prepare` | 4,000、2,400、1,000、1,800 | 无参数、短参数、256 字节参数名、字面量和注释含美元符号，含释放准备结果 |
| `execute` | 同上 | 同四例，含参数复制、准备、绑定、执行和结果释放 |
| `reads` | 直接和预备各 2,000 | 图上按主键查询节点。预备模式复用同一个 `Prepared` |
| `page` | 直接和预备各 100 | 从键 3 反向到达键 1，再正向读取键 2 两次，保留平行边 |

后两种模式均建立三个节点。从键 1 到键 2 有 1,000 条边，再从键 1 到键 3 建一条边，逐行核对全部 1,001 个终点。直接和预备均含参数复制、绑定、执行和结果释放。建图、预热、校验与输出均不计时。`usage` 对图上的预备语句另跑一次，记录成功扣除的工作步数和估算物化字节数。同一版本同一例各进程必须一致，两个版本可有差别。物化计费不能换算成进程峰值。

报告保留整轮的 `samplesNs`。先取八轮的中位数除以每轮调用数，得到进程内的平均单次耗时估计 `ns`。`baselineNs` 和 `candidateNs` 分别取各版进程的中位数。`pairedRatio` 先按对求候选除以基线，再取中位数，可能与前两列直接相除略有不同。批量计时无法给出单请求 p95。结果只代表该机器、语句和小图，不能据此推断存储打开时间或其他遍历形状的收益。

## 十、稀疏邻接的配对审计

[审计对照](compare_audit.py)在 Windows 和 Linux 上运行两份可信的 [`sparse_audit`](../../prototypes/storage/INDEX.md) 程序。请在独立构建目录中使用同一份示例及合成规则编译两版存储库。传入完整的存储库提交号和可执行文件。版本号由调用者声明，脚本核对文件摘要，不能从可执行文件反推版本。

先用相同程序验证流程。下例需从干净的提交构建，报告路径必须尚不存在。Windows 的程序名带 `.exe`。

```bash
cargo build --release --locked -p pavodb-storage --example sparse_audit
rev=$(git rev-parse HEAD)
probe=target/release/examples/sparse_audit
python3 tools/bench/compare_audit.py \
  --baseline "$probe" --baseline-revision "$rev" \
  --candidate "$probe" --candidate-revision "$rev" \
  --base 128 --shape wide-singleton --pairs 2 --report same-audit.json
```

- `128` 的邻接索引只测直接查键。比较分组时选择 `262144` 或 `524288`。每种形状、规模和轮次使用新报告。准备阶段会在系统临时目录创建新库，较大规模需单独预留超过 1 GiB 的进程内存及文件空间。此驱动不设内存上限，不接受已有数据库。
- 复验主键顺序时，用上面同一对程序分别运行 `--base 262144 --shape singleton` 与 `--base 262144 --shape permuted`，使用不同的报告路径。后者只[置换业务主键](../../prototypes/storage/INDEX.md)，从第二个节点起触发精确回查。两组各自查看 `summary.nodePass`，并核对 `usage` 和 `paths`。形状不同的两个文件各自核对摘要。
- 候选程序生成并独立核验图。每次采样都在新进程中使用同一文件，核对程序和图的 SHA-256、两个方向的端点检查、批次路径以及计费。每次校验摘要都要读取文件，不代表冷盘。取 2 到 32 间的偶数对，默认基线先行，下一对交换顺序。可用 `--candidate-first` 改变首对次序。
- `open` 单列只读打开，`audit` 是完整核对。每次先把关系遍历和尾批收尾相加，再统计 `edgeAndFinish`。以每对候选除以基线的比值取中位数 `pairedRatio`，`fasterPairs` 只计严格更快的对。即使两次使用相同程序也可能观察到差异，不以耗时判通过。失败报告保留此前已收集的有效样本。

## 十一、测量输入和失败记录

[共用的读取器](result_json.py)用于稀疏审计、会话测量、试导入、点写批次、K0 工作负载、知识检索与刷新，以及[虚拟机恢复](../../docs/06-build/02-platform-validation.md)的结果行。

- 每份样本、输入标记或结果行须为单个 UTF-8 JSON 对象。任一层解码后重名、非有限数值或无法编码为 UTF-8 的转义文本都会导致解析失败。
- 这些固定结构最多允许 128 层对象和数组，根对象计一层，为汇总报告的外层结构保留编码空间。这个上限只约束测量工具的输入。
- 审计进程已返回时，失败报告保留该进程的资源记录及之前的有效样本。解析失败的结果不放入报告，不生成成功汇总。工作负载在准备阶段收到无效输出时不发布输入标记。

## 十二、核对精确检索输出

[检索对照](compare_retrieval.py)只调用可信的本地 `pavo` 默认特性构建，在内存中生成 160 个节点和 152 条关系。无需单独启动服务。单程序模式用固定预期核对 `rag.search` 的同分排序、来源配额和前缀，`rag.context` 的种子及路径，以及 `rag.global` 的社区与成员。每个过程覆盖 64 组成功和 14 组预期错误。两种调用都要求新报告路径。

```bash
python3 tools/bench/compare_retrieval.py --cli target/release/pavo --report retrieval.json
python3 tools/bench/compare_retrieval.py --baseline "$old" --candidate "$new" --report retrieval-diff.json
```

双程序模式要求文件摘要不同，并逐项比对退出码、标准输出和错误输出。报告保留程序和脚本摘要、已核对的用例数与每个过程的输出摘要。检查结束后重新核对程序摘要。请给 `old` 和 `new` 指定两个独立的程序副本，避开 Cargo 正在写入的目录。通过返回 0，检查失败返回 1，参数错误返回 2。静态索引的召回、耗时和重开仍用第八节单独测量。

## 十三、不重跑工作进程，如何复算授权刷新

[离线复核](verify_refresh.py)只使用[授权刷新](../../docs/04-modules/12-knowledge-search.md)的 v3 原始报告。先保存两份不同的工作进程。在各自的源码检出目录运行 [`refresh_index.py --profile`](refresh_index.py)，每次给 `--report` 指定新路径。使用同一平台、同一份 `Cargo.lock` 和同一规模。A 表示基线，B 表示候选。先跑 A、B，再跑 B、A，也可先 B、A 再 A、B。每两场一对，取偶数对。不同规模分开复核。

例如两轮各一对，将四份报告分为 `base-1.json`、`new-1.json`、`new-2.json`、`base-2.json`。在报告目录以外运行下面的命令，路径按实际位置填写。Windows 和 Linux 均可将通配模式放在双引号内。

```bash
python3 tools/bench/verify_refresh.py --suppliers 1280 --pairs 2 --baseline "reports/base-*.json" --candidate "reports/new-*.json"
```

- 每份上限 2 MiB。按 UTC 开始时间排序，核对实际次序与上一子进程占用时间，允许 32 毫秒时钟误差。每侧的工作进程摘要及修订必须固定，两侧程序摘要必须不同。复核仅检查报告中的身份，构建时仍须独立记录源码和程序来源。
- 每份重新计算排名、召回、资源计数和摘要。只有种子确定的参考向量及精确排序在同一复核进程中复用。最多缓存两种规模和 400 条不可变排序，逐次检查实测返回、可见范围及预算。移除已知计时字段后，所有报告的回执、各次排名、步骤、物化计费、文件长度及其他测量字段需逐项相符。改变索引语义或计费规则时请先单独评审差异。
- `common.widths` 列出各搜索宽度的命中、分母及预算。阶段和窗口的 `Ns` 值为每场中位数，`P95Ns` 为每场 p95。各自再按场汇总。报告同时列出两侧中位数之比 `medianRatio`、逐对 B / A 的中位数 `pairedRatio`、更快的对数和最差配对。保留慢样本和零值。任一对的基线分母为零时，不计算配对比值。检查失败返回 2。
