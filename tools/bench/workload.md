# K0 固定图负载与分阶段测量

> **对应代码** — [驱动](workload.py) · [报告复核](workload_report.py) · [进程计数](workload_process.py) · [生成规则](workload_graph.rs) · [进程内测量](../../crates/pavodb/examples/workload.rs) · [旧版夹具](../../prototypes/storage/examples/workload_seed.rs)
> **维护提示** — 修改生成规则、测量分母、查询形状或计费时同步更新版本、语义核对和命令
> **最后验证** — 2026-12-27

## 一、在本机复验

使用同一源码、工具链和锁文件，在仓库根目录运行。Windows 支持相同命令，可将 `python3` 换成指向 Python 3.9 以上版本的 `python`。

```bash
cargo build --release --locked -j 2 -p pavodb --bin pavo --example workload
cargo build --release --locked -j 2 -p pavodb-storage --example workload_seed
cargo test --locked -p pavodb --example workload
cargo test --locked -p pavodb-storage --example workload_seed
python3 -m unittest discover -s tools/bench -p test_workload.py
python3 tools/bench/workload.py --samples 5 --report smoke.json
```

默认 `--scale small --distribution uniform --stage all --samples 1000`。未指定工作目录时，默认小图和中图运行完毕即清理独立临时目录。`--report` 指向新文件，写入完整 JSON，运行中保留已结束阶段和待测请求数。省略时完整报告写到标准输出。每个子进程默认超时 7200 秒，可用 `--timeout` 调整。默认可执行文件位于 Cargo 的 release 输出目录，可单独指定 `--worker`、`--seed-worker` 和 `--cli`。直接使用可执行文件，勿传启动器。源码打包后不含 Git 元数据时用 `--revision` 记录已核实的提交。

长尾小图的独立工作目录与报告均须事先不存在。更换分布或规模时另建工作目录。临时文件不得与生产数据混用。

```bash
python3 tools/bench/workload.py --distribution long-tail --workspace run-tail --report tail.json
```

## 二、隔离上限与阶段

`--workspace` 在 `all`、`prepare` 或 `seed` 时独占新建目录。后续阶段从同一目录读取 `graph.pavo`，按输入参数和文件摘要核对。表中所有写入使用同步提交。中图和大图应在可丢弃、已设置硬限额的环境串行测量。磁盘还需给重建事务、临时夹具、长读版本和写入副本留空间。大图建议至少预留 8 GiB。

| 规模 | 节点 | 关系 | 准备路径 |
|---|---:|---:|---|
| small | 10,000 | 100,000 | 常规会话 `bulk_insert` |
| medium | 100,000 | 1,000,000 | 常规会话 `bulk_insert`，完整加载常驻图 |
| large | 1,000,000 | 10,000,000 | 64 位环境，旧版夹具生成后离线重建 |

先在外部给每个阶段单独施加内存上限，再用 `--external-limit-bytes N --limit-context LABEL` 记录对应的字节数和限额方式。两个参数只用于报告。查询累计计费、每个 redb 句柄的 16 MiB 缓存、v2 文件逻辑容量、进程峰值和系统硬限制分开核算。平台对进程提交量、驻留量、进程组和文件缓存的计量不同。只在报告核对外部限额确实生效后，比较 `verify` 阶段记录的逻辑字节和该上限。

以下命令展示阶段参数，示例本身未设置操作系统限额。每个进程的限额需要按实际负载分别决定。常驻并发会完整加载图库，大图可能需要十余 GiB，资源不足时务必放在单独的硬限额内，并保留限制器对退出原因的证据。不得用高于宿主可用内存的无限制运行探测极限。

```bash
python3 tools/bench/workload.py --workspace graph-big --scale large --stage seed --report seed.json
python3 tools/bench/workload.py --workspace graph-big --scale large --stage rebuild --report rebuild.json
python3 tools/bench/workload.py --workspace graph-big --scale large --stage verify --report verify.json
python3 tools/bench/workload.py --workspace graph-big --scale large --stage read --report read.json
python3 tools/bench/workload.py --workspace graph-big --scale large --stage reopen --report reopen.json
python3 tools/bench/workload.py --workspace graph-big --scale large --stage concurrent --report concurrent.json
```

- `prepare` 对小中图按 10,000 条一批建点、建边，包含同步提交。记录事务数和节点、关系各自每秒吞吐。大图的 `prepare` 依次执行 `seed` 和 `rebuild`。大图的 `all` 保留工作目录，将常驻并发标为跳过和 `partial`，须另跑 `concurrent`。
- `seed` 用固定格式写出旧版 v2 合成夹具，分批生成 redb 临时内容，再加上版本头封装新文件。空间峰值包括这两份文件。该阶段的时间与写入量仅用于准备夹具。产品导入吞吐只看常规 `bulk_insert`。
- `rebuild` 调用产品 CLI 的 `--indexes rebuild`，从实体重建主键和双向邻接。独占副本，一次同步事务。核对全部索引使用下一阶段。
- `verify` 按序逐个核对类型、值、物理身份和端点，再运行逐键索引校验。原始全图扫描和完整校验分别计时。重开后不改变文件摘要。
- `read` 在同一进程先打开记录读取器，再释放并打开磁盘查询句柄，分别计时。全节点计数仅跑一次，单列 `fullNodeCountMs`。全扫描和完整校验的查询累计限额为平台 `usize::MAX`，仍受外部系统限额约束。
- `reopen` 每次新开只读记录句柄、核对元数据并关闭。包含 redb 页完整性检查，累计进程读取量可达到图大小的数百倍以上。重复前置摘要和读操作可能命中系统页缓存。驱动不刷新系统缓存，不宣称磁盘冷启动。
- `concurrent` 独占新建 `.writer` 副本。常驻打开，固定一个只读事务，用两个线程同步发起读和短写。每次写入后，新会话视图须读到最新值，固定读事务直到释放前始终读到原值。结束后关闭写者，再按需重开核对最后一次提交。小图还独立枚举两跳可达集并核验最短路径。副本在成功后删除，中断时可能留在工作目录。正常关闭后的重开耗时不能当成断电或异常退出恢复时间。

## 三、输入与观测口径

生成器 `splitmix64-spokes-v1` 用固定种子 42 和边序号计算端点。节点主键及物理身份从 1 至 N，`score` 等于主键加 1,000,000。第 i 条关系的物理身份是 N+i。节点 N 孤立，1 号节点的出度 D 为 N/10。前两条关系是从 1 到 2 的平行边，第 3 至 101 条从 1 到对应序号，第 102 条为自环。其余至 D 条的目标按分布生成。第 D+1 至 D+100 条分别是 2 至 101 号节点的唯一出边。其他端点从 102 至 N−1 选取。随机秩 x 的范围为 0 至 N−103，均匀分布用 x，长尾分布用 x² 除以 N−102 向下取整。详细位运算见[生成规则](workload_graph.rs)。

每项先热身 5 次，再计入请求分母。少于 1,000 次标为 `smokeOnly`。正常读查询使用每次 10,000 步和 4 MiB 累计计费。计时从进程内发起调用至接收并核对结果，另记首行。点查和固定读一次只返回一行。高度节点页从上一页边身份之后读 100 条，轮转页码，核对顺序和端点。两跳从主键 1 出发，每批 1 行，返回 100 条，按构造只需展开 100 条首跳和 100 条次跳关系。该值为图结构推导，并非存储访问计数器。另测不存在的主键、10 步超限和首批 16 行后请求取消。预期错误必须返回正确错误阶段才计为成功。

`latencyNs` 与 `firstRowNs` 对成功请求保留原始纳秒数组、最近秩 p50、p95、p99 和最大值。无有效结果返回空统计。短写延迟只计预编译语句执行至同步提交，另行检查新快照。`planned`、`reportedAttempts`、`successful`、`reportedFailures`、`unreported` 和 `notSuccessful` 分列。进程被终止而无报告时，未回报样本仍计入计划分母和未成功数，不猜测实际执行条数。阶段失败退出非零。缺少进程计数或跳过阶段的报告会显示 `partial`，须单看 `status`。

Windows 进程字节用 `GetProcessIoCounters`，峰值用工作集。Linux 进程字节按 `ioSource` 标注的 `rchar/wchar` 口径，峰值用 `wait4` 的 RSS。进程计数包括输出和工作副本，并发副本大小单列 `writerCopyBytes`。系统页缓存、文件系统和统计对象的差异会影响数值。Linux 可用时另列内核记账的存储层读写量。跨平台比较需保留各自计数来源，不把进程写入量等同于设备实际写入量。

[进程计量](workload_process.py)在子进程退出后通过三个临时文件描述符读取逻辑长度。`process.streamFileBytes` 中的 `stdin`、`stdout`、`stderr`、`total` 分别为标准输入、输出、诊断和合计字节数。诊断字段最多展示前 4,096 字节，计量保留完整长度。合计不含驱动自己的报告、其他文件或分配块，不能推算文件系统总峰值或物理 I/O。

正常退出或返回错误码的 Windows 和 Linux 子进程分别记录 `userCpuSeconds`、`systemCpuSeconds` 和 `cpuSource`。Windows 用 [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) 汇总用户态与内核态时间，Linux 取 [wait4](https://man7.org/linux/man-pages/man2/wait4.2.html) 返回的 [ru_utime 与 ru_stime](https://docs.python.org/3/library/resource.html#resource.getrusage)。测量时须直接启动本机程序。Windows 虚拟环境等启动器可能另起进程，原句柄无法反映实际工作进程的成本。这些数值针对整个子进程，包含初始化、请求和退出，不等于某个算子的时延。短进程可能记为零，多线程合计可能超过经过时间。超时后由驱动终止的进程没有这三个字段。

## 四、前后版本的短写对照

在同一台机器上按相同构建参数分别保留两份 `workload` 可执行文件。设置 `BEFORE`、`AFTER` 及其源码提交 `REV_A`、`REV_B`。使用同一份已关闭且经核对的工作集，按 A、B、B、A 顺序串行运行，减少运行时段的影响。以下示例为小图均匀分布。若复用其他规模、分布或外部限额，每条命令须指定相同条件。

```bash
python3 tools/bench/workload.py --workspace paired --stage prepare --report prepare.json
python3 tools/bench/workload.py --workspace paired --stage verify --report verify.json
python3 tools/bench/workload.py --workspace paired --stage concurrent --worker "$BEFORE" --revision "$REV_A" --report a1.json
python3 tools/bench/workload.py --workspace paired --stage concurrent --worker "$AFTER" --revision "$REV_B" --report b1.json
python3 tools/bench/workload.py --workspace paired --stage concurrent --worker "$AFTER" --revision "$REV_B" --report b2.json
python3 tools/bench/workload.py --workspace paired --stage concurrent --worker "$BEFORE" --revision "$REV_A" --report a2.json
python3 tools/bench/workload_writes.py --before a1.json a2.json --after b1.json b2.json
```

[对照工具](workload_writes.py)要求两组样本数、文件摘要、平台、依赖锁、I/O 来源与外部限额一致，任一短写或读快照错误均拒绝汇总。临时复核可给四个并发命令都加 `--samples 64`，正式时延对照保留每项至少 1,000 次。

- `shortWrite.warmupNs[0]` 包含独占句柄首次落盘的完整索引审计。旧工作进程没有热身原始值时 `firstCommitNs` 为 NULL。后续 p50、p95、p99 和最大值仍只来自热身后的成功请求。跨轮统计给出各指标的中位数。
- `processWriteBytesExcludingStdout` 从进程总写入量中扣除本次 JSON 输出的确切字节数，仍含每轮一次同源工作副本和开关库成本。`normalizedDeltaBytesPerCommit` 用前后两组中位写入量之差除以每轮提交总数，包含 5 次热身。负值表示候选进程写入字节更少。提交延迟另看时间样本，不能从字节差推断同步等待时间。

## 五、独立测量按需点写

显式指定 `--stage point` 测量[按需点写](../../prototypes/storage/TRANSACTIONS.md)的受限路径。沿用 `workload` 可执行文件和已核验的合成工作目录。该阶段独立统计，`all` 不会自动调用，原始常驻 `concurrent` 的失败、缺测和分母保持原样。以下示例复用第二节完成准备和核验的 `graph-big`，给驱动和工作进程各施加 512 MiB 限额。长尾工作集另加 `--distribution long-tail`。

```bash
python3 tools/bench/limit_worker.py 512 workload --workspace graph-big --scale large --stage point --samples 1000 --report point.json
```

先确认本机磁盘能容纳另一份工作副本和未回收的快照页。Linux 限制进程虚拟地址空间，Windows 限制进程提交量。报告核对限制器、进程峰值、`logicalBytesExceedDeclaredLimit` 与文件摘要，分开记录两端数值。

- [点写工作进程](../../crates/pavodb/examples/workload/point.rs)在独占新建的 `.point` 副本上打开 `PointWriter`。它不建立常驻实体图。打开时流式核验全部记录与索引，结束后关闭、磁盘 Cypher 重开检查末次分数，再逐项核验索引。两次全量校验可能耗时较长，分别记录为 `writerOpenAndAuditMs` 和 `postIndexVerifyMs`，均包含对应句柄的打开成本。完整审计使用平台 `usize::MAX` 的累计计费预算，进程仍受外部限额约束。成功后删除副本，失败时可能残留，复验须隔离已有文件。
- 两线程测量固定快照读和单字段同步提交，键取孤点主键 N，分数从 N+1,000,000 起每次加 1。双方各热身 5 次，正式各 1,000 次。读者固定原始版本并在第一次提交前创建扫描游标，最后一次提交后仍须取得原值。写者每次仅提交一条等长变更，每次另取新快照核对分数、身份和元数据。普通请求预算为 10,000 步及 4 MiB。短写计时覆盖 `set_i64` 自身，包括最后的同步提交和新版本发布，新快照核对单列在请求计时之外。
- `writerCopyBytes` 是原始副本字节数。工作副本在写前、长读仍固定时及关闭后的长度分别为 `privateBytesBeforeWrites`、`privateBytesWhilePinned`、`privateBytesAfterClose`。这些值是各观测时点的文件长度。设备实际写入、峰值磁盘空间和进程 I/O 要另外计量。
- 限制仅适用于有有效索引的 v2 文件上的单个等长整数更新。未验证批量变更、受约束目录、索引列修改、任意 Cypher 写或常驻会话在同一内存限额下可用。

## 六、整组复核

[矩阵检查](workload_matrix.py)只接受同一平台、工作进程、源码版本和驱动的正式样本。每组包含三档规模各两个分布。可传每阶段独立报告或小中图的 `all` 报告。基线的大图仍须提供独立常驻并发报告。将两组输入放在不同目录，仅传本轮原始 JSON。所用硬限额需另行核实，报告中的声明本身不能证明操作系统已执行限额。

```bash
python3 tools/bench/workload_matrix.py --track baseline --report baseline.json baseline-input/*.json
python3 tools/bench/workload_matrix.py --track point --report point.json point-input/*.json
```

Windows PowerShell 中用 `$files = (Get-ChildItem -File baseline-input/*.json).FullName` 后在命令末尾传 `@files`。点写一组同理。汇总复验各阶段的文件身份、成功和失败次数、首行、原始时延分布与最近秩分位数，保留进程 I/O、峰值内存、退出状态和原始报告摘要。缺阶段、混入其他构建、阶段重复或原始样本与统计不一致、未完成报告返回 2。可验证的失败返回 1 并保留报告。进程在提交采样结果前退出时，所有未报请求仍计入未成功。全部通过返回 0。基线固定为 54,000 次，按需点写固定为 12,000 次，禁止相互填补。

矩阵用已核实的中图 p95 重算两项暂定目标，点查不超过 2 毫秒、两跳不超过 30 毫秒。实测高于目标时相应标志为 `false`，仍可得到完整的正确性测量。原始目标标志与分位数矛盾、无关阶段携带目标或逻辑大小比较与本阶段声明的限额矛盾时，拒绝汇总。比较超内存读取时，还须把同一输入的 `verify` 逻辑大小与 `read` 的限额另行对照。

## 七、原子批次对照

使用已完成 `prepare` 的合成工作目录。[驱动](point_batch.py)检查夹具和程序的摘要，在 128 MiB 进程限额下由[独立测量程序](../../crates/pavodb/examples/point_batch.rs)对源文件加共享锁，复制到新建的临时文件后才写入。源目录需要可用空间。命令中的报告文件必须尚不存在。

```bash
cargo build --release --locked -p pavodb --example point_batch
python3 tools/bench/point_batch.py --workspace graph-big --scale large --distribution long-tail --report batch.json
```

本对照独立于 `concurrent` 和 `point`。按单行、每 64 行一批、每 64 行一批、单行顺序，每轮对相同 1,024 个主键递增整数，分别同步提交 1,024、16、16、1 次。另一个线程查询旧快照。轮次计时为写入循环的墙钟耗时，不含复制、打开审计、读者汇合和事后复核。不同提交次数意味着不同的原子边界。必须逐笔确认时不能直接换算成批量吞吐。

最后验证第 4,096 项非法时无部分更新，随后提交合法的 4,096 行。核对旧版与当前值，关闭重开复核每个目标、元数据和全量索引。进程 I/O 与峰值内存包含副本和审计。失败时保留非零退出及当前阶段的可用记录，不将其计入成功轮次。

## 八、单进程磁盘会话

[会话驱动](disk_session.py)校验现有夹具及其生成标记，建立私有临时副本。命令示例使用上文 `--stage prepare --scale large --distribution long-tail` 产生的目录，要求能同时容纳源和工作副本。

```bash
python3 -m unittest discover -s tools/bench -p test_disk_session.py
python3 tools/bench/disk_session.py --workspace large-long-tail --scale large --distribution long-tail --report session-large.json
```

自动安装 128 MiB 单进程限制，在同一个 `pavo --disk-session --write` 子进程内执行 1,000 次主键点查、100 次两跳、100 次双行原子更新，逐批对照固定版本与最新版本。每次两跳核对 4 批共 100 行的路径顺序和重复边。另校验批间取消、超限后的合法读取、释放固定版本和首尾两次审计信息。报告有 1,407 项操作，批次确认帧不另计。错误前核实的操作计入 `verified`，失败和未检部分保留在 `remaining`。输入帧由脚本预生成，只测全程及打开耗时，不代表实时客户端往返延迟。硬限制口径见[平台说明](LIMITS.md)。

本组 P1 回放、逐笔计时和中断演练对相同操作使用[同一终帧检查](workload_report.py)。本组小批次的每行回复含 LF 最多 64 KiB，字段不能重名，数值必须有限。两行都要发生变化的 `set` 要求成功类型、预期修订、两行变更和正整数编码字节数，不能同时包含错误或提交状态不明的字段。普通整场回放出现诊断输出、超时或回复截断时失败。旧报告复算请保留当时的原始驱动及计量脚本，切勿将旧摘要改成新文件的摘要。

### 1、交替比较两份 CLI

[开库对照驱动](compare_sessions.py)依次启动原会话驱动，每次独立限额、建立副本并校验全部请求。使用同一系统的两个 release 程序，源码提交必须通过构建记录另行核实。为每个版本单独设置新目录 `CARGO_TARGET_DIR` 和 `CARGO_BUILD_BUILD_DIR`，保留各自的构建日志与程序摘要。仅切换源码目录并复制最终程序仍可能复用另一版的路径依赖。以下环境变量分别指向程序和对应完整 Git 提交，输出目录须不存在。

```bash
python3 -m unittest discover -s tools/bench -p test_compare_sessions.py
python3 tools/bench/compare_sessions.py --workspace large-long-tail --scale large --distribution long-tail \
  --baseline "$OLD_CLI" --baseline-revision "$OLD_REV" \
  --candidate "$NEW_CLI" --candidate-revision "$NEW_REV" --pairs 4 --out session-pairs
```

每对先后顺序依次为 AB、BA，至少两对且总对数为偶数。不单独预热，不清系统页缓存。每次使用同一输入，旧程序和新程序都必须支持被测会话协议。驱动逐次核对程序与会话脚本摘要、夹具、请求流、初始信息中除耗时外的字段、审计次数、1,407 项工作量及计量来源。任意命令失败或输入不匹配立即终止，已经写出的单次报告保留，只有全数通过才写 `summary.json`。

汇总给出每个版本打开毫秒数的中位数、两者之比 `openRatio`（候选除以基线）、最大内存峰值，以及所有进程都有读取计数时的读取量中位数。逐轮保留总秒数，系统支持时另列存储层读取量。开库计时由 CLI 报告，进程计数覆盖全程。不能把全程字节量当作开库独占的物理读取量，也不能从这一对照推断其他规模或卷的冷启动时间。

[会话对照](compare_sessions.py)在汇总前检查进程计量脚本的摘要、平台的 CPU 计量来源、用户态与系统态秒数、流文件的长度合计。`medianCpuSeconds` 是各次用户态与系统态时间之和的中位数。`maxStreamFileBytes` 为流文件合计逻辑长度的最大值，另保留逐次明细。

[离线复核](verify_sessions.py)直接读回 `summary.json` 和每一场的原始报告。支持从 `279816c` 起含 CPU 计数、流文件长度及计量脚本摘要的 v1 报告。早期同名 v1 缺少这些字段，不能按这套方法复核。使用与当时字节一致的 `disk_session.py` 和 `workload_process.py`。报告目录中只放这一轮的 JSON，不要改名或合并多轮。

```bash
python3 -m unittest discover -s tools/bench -p test_verify_sessions.py
python3 tools/bench/verify_sessions.py session-pairs
# 若原来先跑的是新版，以原候选为基线，交换两侧后重算
python3 tools/bench/verify_sessions.py session-pairs --swap
```

复核程序按预定次序读取各场，重新生成输入、操作数和首帧预期字段，核对报告的版本、程序摘要、夹具、预算、计量来源与汇总。要求无标准错误输出。每场在启动子进程前记录 UTC 时间，必须按原顺序递增。复核开库耗时能否落在整场内，以及相邻两次启动的间隔能否容纳前一次子进程。考虑 Windows 部分计时器每次跳变约 15.625 毫秒，两项检查均允许 32 毫秒的计时差。墙钟回拨导致顺序或间隔无法核实时，保留原记录另测。

开库单位为毫秒，整场和 CPU 单位为秒。每列的 `medianRatio` 为两侧各取中位数后相除，`pairedRatio` 为逐对计算候选除以基线后取中位数。比值小于 1 表示候选更快。最慢比值并列时保留最早的轮次。基线中有零时，成对比值和最大比值的轮次留空，仍计入总对数。单独的中位数比只在分母为零时留空。

报告仅含输出摘要，离线时无法重放逐帧检查，也不能只凭报告证明程序对应的源码。另行保全可信构建、原始夹具和完整记录。

### 2、测量每次回执与快照持有时间

[交互测量](session_latency.py)适合定位单次慢写。使用与上节相同的已核对夹具和 128 MiB 进程限制，逐条等待答复，收到批次后才发送下一页确认或取消。每场从新的独立副本开始。需要为副本及其扩容留出空间。下例比较跨全部写入持有旧版和首次写入前就释放两种情况。报告必须使用新路径。

```bash
python3 -m unittest discover -s tools/bench -p test_session_latency.py
python3 tools/bench/session_latency.py --workspace large-long-tail --scale large --distribution long-tail \
  --cli "$NEW_CLI" --revision "$NEW_REV" --report pinned.json
python3 tools/bench/session_latency.py --workspace large-long-tail --scale large --distribution long-tail \
  --cli "$NEW_CLI" --revision "$NEW_REV" --pin-writes 0 --report released.json
```

`--pin-writes N` 取 0 至 100。默认 100 完整保留 P1 请求顺序。0 在固定版本 0 后立即释放。1 至 99 在第 N 次写入的旧版点查完成后释放。剩下的旧读位置改为相同键的当前值检查，标为 `released`。每场仍有 1,407 项操作，含 100 次双键更新、取消、步数耗尽、恢复读取和末尾状态核对。显式加 `--statement-cache` 时还要求起始计数为空，结束时 2 个条目、1,301 次命中、2 次未命中且无淘汰或跳过。

`labels` 和 `responseNs` 逐项对应。从准备好本次请求字节后、写入管道前开始，到读到终帧整行为止。计入调度、管道、中间批次解码和确认，不计入终帧解码与结果校验。首个 `info` 可能包含启动和开库等待，在 `latencyNs` 单列为 `firstInfo`。分组分位按升序向上取整的秩统计。100 笔写入的 p99 是第 99 个值，应另看最大值和对应序号。默认 900 秒超时覆盖整个 CLI 会话，不能据此给出单笔提交的上界。

`fileBytes` 在首条状态和每次成功写入回执后读取，`closedFileBytes` 在进程退出后读取。均为文件逻辑长度，不能据此推断实际分配、刷盘量或空闲空间。回执耗时无法直接拆出存储层成本，也不能与一次性喂入整份请求的整场耗时互换。程序、驱动、请求、输出、夹具和标记均保留摘要。报告不含原始帧，重放需保留对应输入和程序。

可选的 `--observe-allocation` 同时记录文件系统报告的分配字节数。参数可与 `--verify-reopen` 或 Windows 的 `--windows-sparse-copy` 组合。以全程固定读版本的普通副本为例。

```bash
python3 tools/bench/session_latency.py --workspace large-long-tail --scale large --distribution long-tail \
  --cli "$NEW_CLI" --revision "$NEW_REV" --verify-reopen --observe-allocation --report allocation.json
python3 tools/bench/verify_latency.py allocation.json
```

`allocation.samplesBytes` 和 `fileBytes` 按序一一对应。下标 0 为初始状态，1 至 100 为各次写入成功后。`allocation.closedBytes` 在进程退出后、可选重开前读取。Windows 通过只读元数据句柄读取 [FILE_STANDARD_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_standard_info) 的 `AllocationSize` 与 `EndOfFile`，Linux 取同次 [stat](https://docs.python.org/3/library/os.html#os.stat_result.st_blocks) 的 `st_blocks × 512` 与 `st_size`。分配量可能低于或高于逻辑长度，不能推算设备写入量、独占空间或两次采样之间的峰值。采样在单笔计时之外，会增加请求间隔和整场时间。

[复核器](verify_latency.py)对存在的 `allocation` 校验平台、样本数和各值，另列初始、末笔、关闭后和已采样最大值。省略选项时不产生该字段。

### 3、关闭后核对数据和 Windows 副本属性

使用 `--verify-reopen` 对闭库后的副本做第二次核对。该步骤在计时窗口外另启一个只读 CLI，独立应用 128 MiB 和 `--timeout` 限制。要求只审计一次、会话版本从 0 开始、没有固定旧版、图的规模不变。检查节点 1、2 都是更新后的值，节点 3 保持原值，并核对重开前后的文件摘要。报告中 `reopen` 单列 `process`、`fileSha256`、`outputSha256` 和 `verifiedNodes`。不要将两次开库的耗时相加后归给写请求。

Windows 可在同一个已经核对的图上分别执行下列命令。两次都使用全程持有快照的默认计划。请换用当前构建的完整路径和提交号。保留足够空间，以便普通副本完成扩容。

```powershell
python tools/bench/session_latency.py --workspace large-long-tail --scale large --distribution long-tail `
  --cli $NewCli --revision $NewRev --report ordinary.json --verify-reopen
python tools/bench/session_latency.py --workspace large-long-tail --scale large --distribution long-tail `
  --cli $NewCli --revision $NewRev --report sparse.json --windows-sparse-copy
```

`--windows-sparse-copy` 自动启用只读重开。在临时目录复制出独立的 `clone.pavo` 后，才用系统的 [fsutil sparse setflag](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/fsutil-sparse) 设置稀疏属性。检查单链接、普通文件、无重解析点和设置前后的文件身份。非 Windows 拒绝这个选项。设置或核验失败时不回退、不提升权限。实验只对本次私有副本生效，原始夹具、数据库默认创建方式和写入协议都保持不变。

`sparseCopy` 与 `verifyReopen` 记录是否请求上述检查。默认都为假。对照同一输入时还要核对提交、程序、计划、计量脚本和请求的摘要，比较 `fileBytes` 及 `reopen.fileSha256`。文件系统、剩余空间和其他任务会影响长尾，按普通和稀疏两种先后顺序分别复测。

### 4、离线复核单场时延

保留与测量时一致的 `disk_session.py` 和 `workload_process.py`，然后执行下列命令。

```bash
python3 -m unittest discover -s tools/bench -p test_verify_latency.py
python3 tools/bench/verify_latency.py pinned.json
```

[复核工具](verify_latency.py)读取一份不超过 2 MiB 的成功报告。用当前计划和计量脚本核对摘要，按分布、规模和释放位置重建请求序列，重算操作数、分类分位和最慢一笔。输出的 `slowestWrite` 从 1 起，并列时取首笔。`writeNs` 以纳秒为单位。另核对进程限制、首末状态、缓存、101 个文件长度样本和可选重开记录。开库时间不能与第二个及后续操作占用的时间相冲突，允许 32 毫秒时钟误差。旧报告同时缺少两个新开关时，按未启用处理。无效报告退出 2。

逻辑值总量不能超过本组设置的 4 GiB 上限。启用重开核对时，按同一份七行请求的 UTF-8 字节数复核标准输入长度，两个平台均用二进制文件传入。标准输出至少应容纳七帧必需字段及换行，至多为七帧各 64 KiB（含换行）。状态帧可含额外字段。两处点写目标的终值已改变，闭库副本与原始夹具的摘要应不同。重开的七帧与完整写会话的输出摘要也应不同。

这是对报告内部一致性的检查。除上述差异检查外，程序、交互驱动、夹具、标记、响应和闭库文件的外部摘要只检查格式。仅凭这些摘要不能验证实际数据、进程身份、稀疏属性或测量经过。需要独立重放时，保留相应提交、工具链与合成输入。

### 5、中断指定的一次双行写入

[中断驱动](session_crash.py)从同一组已核对的合成输入开始。它以 128 MiB 单进程限制执行 P1 的前缀，持有版本 0，逐帧核对到目标写入为止。每次只试一个时点。以第 55 笔为例，以下命令分别验证未发送、发送后等待 1 毫秒和已读成功答复。

```bash
(
  python3 -m unittest discover -s tools/bench -p test_session_crash.py || exit "$?"
  out=$(mktemp -d) || exit "$?"
  printf '报告目录 %s\n' "$out"
  for trigger in before 1 ack
  do
    python3 tools/bench/session_crash.py --cli target/release/pavo \
      --workspace large-long-tail --scale large --distribution long-tail \
      --write-number 55 --trigger "$trigger" --report "$out/cut-55-$trigger.json" || exit "$?"
  done
)
```

- `--write-number` 取 1 至 100。程序按[会话计划](disk_session.py)选取对应的双键更新。若使用其他构建，显式指定 `--cli` 和对应的完整提交号 `--revision`。报告必须使用新路径。Windows 可另加 `--windows-sparse-copy`，只对本轮新建的私有副本设置稀疏属性。
- `--trigger before` 在发送目标写入前结束写进程。`ack` 等到读完并验证成功帧。整数 0 至 60000 表示刷新请求后至少等待的毫秒数，0 表示不主动等待。结束子进程后继续读取管道中已有的字节。实际间隔 `flushToKillNs` 以纳秒记录，包含调度开销。未发送时不记录间隔。计时中断不保证能在提交前结束进程。
- `--timeout` 默认 900 秒。它限制初始写进程的回放时间，必须长于指定的等待间隔。恢复时每次客户端请求和关闭各自使用这个时限，最后的只读进程另计。它不限制复制、摘要计算和整个驱动的总耗时。
- `reply` 按实收情况记录 `notSent`、`missing`、`partial` 或 `ack`。前者必须恢复整对旧值，最后一种必须是整对新值。没有完整帧时允许两种结果。完整错误帧、字段矛盾或多条答复都判为失败。恢复写者首先点查键 1、2 和未改动的键 3。只有三者都符合要求，才写一对不同于上述两种状态的新值，等待正常关闭，再启动独立的只读进程核对三个键与文件摘要。
- `openNs` 从建立恢复写会话前计至首次审计和启动握手结束。`closeNs` 只计复写后关闭该写者所需的时间。新写入的成功回执记在 `followup`，与中断处的 `reply` 分开。复写只证明合成副本能继续写，业务重放仍须依据[恢复手册](../../docs/05-maintenance/02-recovery.md)单独判断。

驱动只向临时副本发送写请求，结束时核对原图、标记和 CLI 摘要。与时延实验一样，需要可容纳完整副本和扩容的本地空间。检查范围限于进程中断、指定三行和重开审计。未模拟整机断电。

## 九、按需查询的统计开销

[对照驱动](profile_sessions.py)每次启动独立的 [Rust 进程](../../crates/pavodb/examples/profile_sessions.rs)。输入为前述已验证、已建索引的工作目录。关闭所有写者。开始和结束都对照源文件、生成规则、标记和程序摘要。Windows 的示例路径末尾增加 `.exe`，也可用 `--worker` 指定已构建的文件。

```bash
cargo build --release --locked -p pavodb --example profile_sessions
python3 tools/bench/profile_sessions.py --workspace large-long-tail --scale large \
  --distribution long-tail --pairs 6 --samples 100 --report profile-large.json
```

每对先后顺序交替，先普通读取再采集计数，下一对反过来。另有一次独立逐行计时，不混入前两组。每进程限制 128 MiB，完整审计一次，计时范围见[磁盘索引](../../prototypes/storage/INDEX.md)。不清系统缓存。进程内复用一个不可变读取器。每项预热 5 次，默认再测 100 次，逐次核对页、顺序、错误阶段和统计稳定性。包括主键命中与未命中、热点两跳、单入边节点反向再正向两跳、第二页取消、预算拒绝、复用后读取。固定快照跨实际写入另由第八节验证。

`latencyNs` 从调用前至返回，含收集各批，核对结果和编码报告不计入。`firstRowNs` 是驱动收到首个非空批次的时间，和 `profile.timing.firstRowNs` 的产出时刻不同。报告保留逐次数据，按最近秩汇总。开库每组仅六轮，p95 即最大值，不推断尾延迟。`reviewOver5Percent` 列出计数模式相对普通模式中位耗时增加超过 5% 的查询。此项提示复查，不改变正确性结论。比较不同程序的默认路径另用第八节驱动。

## 十、只读试导入

[试导入驱动](import_preview.py)使用同一份已建索引的源文件，安装 512 MiB 单进程限制。每次进程只进行一次完整审计，在同一份只读快照上预览 12 个独立请求。包括 1、4095、4096、4097 行，批内新增端点、末行错误、重复键、平行边、自环、更正、预算拒绝和取消。

```bash
cargo build --release --locked -p pavodb --example disk_import
python3 tools/bench/import_preview.py --workspace large-long-tail --scale large \
  --distribution long-tail --report preview-large.json
```

[负载程序](../../crates/pavodb/examples/disk_import.rs)只读源文件，不创建临时图或批间状态。外层记录进程峰值、全程 I/O 和文件摘要，程序内分别记录审计和预览的时间、累计预算及首个错误位置。进程写入量包括标准输出，不能据此推算数据文件写入量。参见[输入格式与限制](../../docs/10-developer-api/02-resumable-import.md)。本实验不覆盖可恢复提交。

试导入程序不改标准输入，只顺序输出。此时 `process.streamFileBytes.total` 也是三个临时文件的合计逻辑峰值。资源字段的口径见第三节。
