# 升级、回退与恢复演练

> **对应代码** — [模式迁移](../../crates/pavodb/src/migration.rs) · [变更账本](../../crates/pavodb-knowledge/src/ledger.rs) · [双路径演练](../../tools/bench/recovery_drill.py) · [连续恢复](../../tools/bench/soak.py) · [离线复核](../../tools/bench/verify_soak.py) · [会话复用](../../tools/bench/session_lifetime.py) · [并发读取](../../tools/bench/shared_readers.py)
> **维护提示** — 文件格式、确认点、索引策略、授权或恢复目标变化时重做冷副本、丢失回执和切换后回退验证
> **最后验证** — 2026-12-27

## 一、先确定能恢复到哪里

当前对象是 PavoDB `0.1.0-preview.1` 的本地开发副本。准备两个受限目录，保留原件与新副本。当前权限文件、身份来源、备份、切换时的写入清单和可重放的事件都需独立保管。仅有过期索引或查询缓存时，无法据此还原账本。

| 故障 | 要求保留的状态（RPO） | 恢复时间目标（RTO）与起止点 |
|---|---|---|
| 本地提交前中断或成功回执已送达 | 分别恢复完整旧图或完整新图。已确认写入丢失数为 0 | 合成小图在 60 秒内重开、逐项复核并验证可再写。虚拟机试验从重新开机计时 |
| 已发送提交但没有读到结果 | 允许完整旧图或完整新图，不能混合。查清前不重复写入 | 同上。未查清时保持停写并升级处理 |
| 升级后需要回退，原副本和增量齐全 | 已确认增量丢失数为 0。对齐事件、键、端点、证据和当前权限 | 每种小样本从开始复制到新路径通过查询和索引核对，以 60 秒为演练目标 |
| 设备损坏且缺少后续事件 | 最多恢复至已独立保管且验证过的备份或连续增量末尾 | 无统一时间承诺。先盘点缺口与可用空间，经数据所有者确认再切换 |

60 秒是小型合成样本的工程目标。大图的打开、完整扫描、重建和审计需按本机测量另定窗口。尚无跨机同步提交、自动故障切换或生产 SLA。单机突然断电、设备缓存与文件系统语义需在实际部署条件另验。

## 二、切换前

1. 暂停写入，排空服务和应用的事务，关闭占用文件的进程。保留原二进制、配置、历史授权变更、文件摘要、容量上限、索引字段列表和最后一次业务确认。当前授权必须独立核对，禁止用旧权限覆盖已经发生的撤权。
2. 按[文件合同](../10-developer-api/00-overview.md)识别版本。v1 只读并复制为 v2。未知版本停止。约束目录需要能理解对应约束的读写者。Kuzu、Ladybug 只能经[逻辑迁移](../../tools/migration/README.md)导入新库。禁止直接更换文件头或让旧程序试写原件。
3. 需要保全字节时在正常关闭后复制文件，在收发两端计算 SHA-256。普通图可用 `pavo --copy source.pavo new-dir` 创建独立快照。该命令需要整图驻留和支持硬链接的可信本地卷。它先在全新目录写入 `candidate.tmp`，重开核对快照及基本索引后才发布 `new-dir/graph.pavo`。失败或进程中断时请勿切换到临时文件。发布后若还留有临时名称，它可能与正式文件指向同一份内容。需按清单单独恢复可选属性索引。超出默认容量时在各次重开显式设置足够的 `--max-graph-bytes`，另用 `--max-open-records` 防止操作不适合常驻的图。
4. 有模式变更时，调用 [`plan_migration`](../10-developer-api/00-overview.md) 检查列、主键、约束、端点、查询探针与 `index_impact()`。验证正常、重复、缺失和冲突输入。删除列或无法重建的属性索引需事先确认。使用支持硬链接的本地卷和全新目录调用 `publish_copy`，过期或失败就停下，保留源库。临时文件和未验收目录禁止切换。
5. 在副本上执行 `pavo --records info new-dir/graph.pavo` 和 `pavo --indexes verify new-dir/graph.pavo`。另核对主键、类型、高水位、关系两端、自环、平行边、业务查询及其实际结果。核对后再切换应用路径，按单一写者恢复服务。用普通身份执行一次允许请求和一次拒绝请求。

## 三、丢失应答、磁盘满和索引损坏

- 停写并保留现场。释放空间时只清理确认可重建的其他文件。对有异常退出痕迹的 v2 工作副本，先用有足够内存和权限的当前程序按 `--existing` 打开以恢复。切勿把路径拼错后的空库当作恢复成功。只读或按需模式可能拒绝需要恢复的文件。
- 恢复后，比较最后一批写入涉及的全部节点、关系及业务版本。完整新值已存在时记录原操作已经生效。完整旧值时仅在能证明原操作未生效并且前置版本未变化后重放。混合、找不到依据或出现其他写者时停止。通用 Cypher 没有自动的跨请求幂等键。
- 对底层记录可信、仅派生索引需要重建的已关闭副本，用 `pavo --indexes rebuild copy.pavo`，随后执行 `--indexes verify`。可选属性按[索引维护](../../prototypes/storage/INDEX.md)显式指定完整集合。记录损坏、空间不足或重建结果不明确时保留原件，重开核实或换用已验证的备份。禁止忽略损坏强行发布。
- 除数据库大小外还要预留源文件、目标文件、临时快照页、读事务固定页和回退副本的空间。按需点写关闭前应让长读释放快照。长时间持有快照时，即使节点值长度不变，文件也可能增长。

## 四、应用回退与知识副本

**尚无新增写入**时，关闭新写者，核实源摘要、程序版本和当前权限，重新指向原库。**已经确认新增写入**时，从切换前副本创建第三个工作目录。按被保留的业务操作及版本顺序追平，验证后再切换。目标模式无法表达新数据、缺少业务日志或不清楚操作是否成功时，禁止直接换回旧库。

[知识账本](../04-modules/08-knowledge-journal.md)在专用库中运行。用 `backup` 生成一致副本，记录流名、序号和摘要。重开后从目标 `head` 取游标。用 `changes` 与 `replay` 或 `catchUp` 逐页追平，确认后再推进位置。重复投递应返回 `written=false`。流不一致、缺页或摘要分叉时从新副本重建。落后副本不可对外提供旧权限下的数据。

查验头部与可信源一致后，按当前授权重新验证历史视图，核对可见来源、撤回、限定条件、证明及社区。用新目录重建[检索索引](../04-modules/12-knowledge-search.md)，核实覆盖版本、精确结果与索引结果。清理旧副本按数据保留策略单独执行。客户端已经导出的副本也需要单独处置。

## 五、复跑演练

在仓库根目录运行，使用新报告文件。脚本自动选择当前平台文件后缀，只操作临时目录中的固定合成数据，不接收业务库路径。

```bash
cargo build --locked --release -p pavodb -p pavodb-knowledge -p pavodb-runner
python tools/bench/recovery_drill.py --bin-dir target/release --rounds 3 --report recovery.json
python tools/bench/commit_crash.py --runner target/release/pavo-runner --report interrupted.json
```

Windows 上为最后一项的运行器路径补 `.exe`。中断命令仅结束自己的测试进程。[换机清单](../06-build/02-platform-validation.md)另列隔离虚拟机断电和磁盘写满步骤。

双路径演练对普通图重放一份已知原子批次，重建两个属性索引并对比常驻、按需结果和访问计划。知识库从序号 2 追至 5，逐条重复投递，重建检索并复核当前与历史视图。准备夹具的时间不计入恢复。任一核对失败返回 1，正确但超过目标返回 2，全部通过返回 0。报告记录逐次耗时、文件与二进制摘要。各平台证据分开保留。

## 六、单机连续恢复

### 1、确认写与丢失回执

[连续恢复工具](../../tools/bench/soak.py)只在临时目录创建合成 v2 副本。锁定同一候选程序并指定新报告路径。默认运行 86400 秒，每轮做 32 次分页取消、固定快照和确认写，随后在待续页中断写进程，按可写模式恢复，再经只读审计复核全部内容。每轮另查一份已关闭的冷备，轮间默认暂停 30 秒。恢复与冷备的只读进程都必须正常退出。主动中断只接受当前平台预期的强制结束状态，Windows 上为 `1`，POSIX 上为 `-SIGKILL`。检测到提前退出、意外退出码或关闭时被超时清理均记为失败。

可选 `--lost-receipt` 在每轮首次恢复后单独发送一批两行更新。奇数轮立即中断，偶数轮等待约 5 毫秒再中断。驱动不读取写回执，即使响应已在管道中，结果仍按调用方未知处理。第二次重开后，两行必须同为旧值或同为新值，先前已确认的第一行也必须完整。将实际旧值和新值次数分别记入 `unconfirmedOld` 和 `unconfirmedNew`，均不计入 `acknowledged`。一次运行未必遇到两种结果。需要区分完整、部分或缺失的管道回执时另用[提交中断演练](../../tools/bench/commit_crash.py)。

### 2、离线复核

下列命令先短测，再独立复核正式长测。Windows 的候选程序加 `.exe`。复核工具只读日志，提供 `--cli` 时另对比程序摘要，不启动候选进程。

```bash
python tools/bench/soak.py --cli target/release/pavo --report short.jsonl --seconds 30 --pause 1 --lost-receipt
python tools/bench/verify_soak.py short.jsonl --cli target/release/pavo
python tools/bench/soak.py --cli target/release/pavo --report soak.jsonl --lost-receipt
python tools/bench/verify_soak.py soak.jsonl --cli target/release/pavo --require-24h
```

版本 2 日志有一条初始记录、每轮一条完整记录和唯一终态。驱动在开始和每轮结束核对候选程序 SHA-256。复核工具按运行标识、进程、参数、时序与批数核对每行，重算已确认写、取消、断开、冷备及可选回执分类。它还从每轮采样重算主写进程的最大句柄或文件描述符数、峰值驻留内存、两份数据文件的最大合计大小、最慢恢复和最长周期。每次恢复限 60 秒，单轮工作限 180 秒。准备夹具最多 60 秒，轮间计划暂停和收尾各容许 5 秒额外延迟，墙钟与单调时钟的累计差异不得超过 5 秒。容差内的短暂停顿和未被采样发现的程序替换无法据此排除。

连续恢复与下节的单写进程都从上一条采样的计时时点计算暂停。记录检查和写出占用这段时间。已到截止时点就直接检查停止标记并继续，不再额外睡满一轮。系统调度、写出或其他开销仍可能超出容差。判据和原始时戳保持不变。

遇到 `fail` 时，复核输出的顶层计数沿用失败末行，可能包含尚未完成的操作。用 `lastComplete` 查看上一轮通过复核的计数和时长。没有完整轮次时为 `null`。若失败记录带有可识别的下一轮起点，`attemptGap` 列出轮次、实测间隔、允许范围和是否在范围内。第一轮检查准备时间，其余检查轮间间隔。缺少起点、次序不符或时间不可用时留空。间隔符合要求也不能把失败轮计入验收。

复核通过返回 0。缺尾、损坏、错序、失败或候选不符返回 1。指定 `--require-24h` 后，完整短测和缺少逐轮证据的旧格式报告返回 2。只有同次版本 2 运行的计划和最后一轮实测均达到 86400 秒、终态成功且全程复核通过，才认可 `completed24h=true`。请保留原始报告，禁止拼接短测。此项测量只覆盖单机合成循环，设备掉电和最低系统版本另验。

## 七、单个写进程的持续复用

[会话持续测试](../../tools/bench/session_lifetime.py)观察一个写进程处理多轮请求后的状态和资源使用。另起新报告，Windows 将程序名换成 `pavo.exe`。驱动只使用三节点临时图，计数依赖 Windows 或 Linux。工具只接受程序路径，不接收数据库路径。

```bash
python tools/bench/session_lifetime.py --cli target/release/pavo --report writer.jsonl --seconds 20 --interval 3 --batch 4
python tools/bench/session_lifetime.py --cli target/release/pavo --report writer.jsonl --verify
python tools/bench/session_lifetime.py --cli target/release/pavo --report cached.jsonl --seconds 20 --interval 3 --batch 4 --statement-cache
python tools/bench/session_lifetime.py --cli target/release/pavo --report cached.jsonl --verify
```

可选的 `--statement-cache` 生成 `writer-cache-v1`，默认仍为 `writer-v1`。启动先查全图一次。每次写入前的取消和预算耗尽各访问同一全图语句一次，写入后用同一条点查分别读取新旧快照，每批末再查全图。第一个完整批次后应只有两条语句、两次未命中，后续字节数保持稳定。在线和离线都对照累计查询次数、占用、上限和淘汰，缺计数或条目异常增长时失败。`--verify` 按报告首行选择口径，无需传缓存参数。

`--seconds` 必填，取 1–604800 的整数。`--interval` 是两批间的暂停秒数，取 1–60，默认 5。`--batch` 是每批独立确认的写请求数，取 1–128，默认 8。每次写入前交替取消第一页和第二页后的请求，再发出一条必定耗尽预算的查询。核实两份未完成统计，固定旧快照，写入一条整数更改，核对回执、旧快照和当前读的值与会话修订。每批后检查全部数据与开库审计次数。写进程必须正常结束，随后由新只读进程重开、检查并正常退出。

驱动在写进程完成初始检查后开始计时，第一批无需等待，末次只等待剩余时长。每批后记录进程峰值工作集或峰值 RSS、当时的句柄数或文件描述符数和源文件逻辑长度。输出列出起始、结束与最大样本。句柄和文件长度可能错过批内瞬时峰值，进程峰值也不等于当前内存。分析长期变化需保留原始序列。

普通运行结束会自动复核。`--verify` 只读报告和程序文件，检查摘要、运行身份、批次顺序、时长、关闭与重开结果。缺行、计量不足、非零关闭或意外追加均返回非零。单轮间隔超过计划暂停加 60 秒、等待少于应有值超过 50 毫秒或墙钟与单调时钟相差超过 5 秒也需调查。这里只验证同一客户端串行复用，不能替代上一节的中断恢复、24 小时验收或并发负载。

## 八、两个只读进程共享一个文件

用[双读演练](../../tools/bench/shared_readers.py)检查分页等待是否影响另一个会话。驱动只创建一份三节点临时图，不接收用户库。Windows 和 Linux 使用与单写演练相同的计时及进程计数来源。以下命令分别运行和离线复核。

```bash
python tools/bench/shared_readers.py --cli target/release/pavo --report readers.jsonl --seconds 20 --interval 2
python tools/bench/shared_readers.py --cli target/release/pavo --report readers.jsonl --verify
```

两个进程分别只读打开同一文件，开启语句缓存并先查一次全图。第一个会话读到第一页后暂停确认。第二个会话先按主键读取，再以一步预算扫描并得到预期的预算错误。第一个会话取消分页，两端分别带不同参数点查。每轮交换一次角色，两个方向都完成才计一轮。

第 `n` 轮结束后，两个进程都应只审计一次、各有两次未命中及 `5n−1` 次命中。交换前两端命中数应相差一。每次采样都核对两端的进程身份、缓存占用、句柄数、内存峰值、单调时间与墙钟、文件摘要。报告中的 `cancelled` 与 `exhausted` 分别累计两端的次数。两端正常关闭后，用新进程重开核对完整内容和原件摘要。该演练不覆盖写者并发、吞吐量或崩溃恢复。

## 九、提前结束长测

连续恢复、单写进程和双读演练都可在启动时指定 `--stop-file`。为每次运行新建专属目录，报告和停止标记使用两个不同的文件名。标记的父目录必须存在，标记本身在启动前必须不存在。不要让其他任务复用这个目录。未指定标记路径时仍按计划运行。

### 1、发出停止请求

从仓库根目录启动一项演练。下例中 `drill-a` 和 `drill-b` 是各自新建的空目录。Windows 将 CLI 路径换成 `target/release/pavo.exe`。

```bash
python tools/bench/soak.py --cli target/release/pavo --report drill-a/check.jsonl --lost-receipt --stop-file drill-a/stop
python tools/bench/session_lifetime.py --cli target/release/pavo --report drill-b/check.jsonl --seconds 3600 --stop-file drill-b/stop
```

确认报告已开始写入后，在另一终端的同一工作目录创建对应的空文件。例如提前结束第一项时，在 Bash 运行 `touch drill-a/stop`，在 PowerShell 运行 `New-Item -ItemType File -Path drill-a/stop`。第二项使用 `drill-b/stop`。保留标记直到驱动退出。工具只检查普通文件是否出现，不读取内容，不删除标记。不要用目录或符号链接代替。

第一轮一定会开始。驱动在每轮完成后检查标记，轮间暂停时每次等待至多 200 毫秒再查。正在进行的写入、故障注入及恢复仍按原流程完成。实际停止时间还取决于本轮耗时、调度和清理。连续恢复须核实本轮已确认状态和冷备，单写进程须完成整批、采样、正常关闭并由只读进程重开核对。双读演练须完成两个方向的查询并通过关闭与重开核对。收尾失败不能记为已停止。强制结束进程可能只留下部分记录。

### 2、复核终态

```bash
python tools/bench/verify_soak.py drill-a/check.jsonl --cli target/release/pavo --require-24h
python tools/bench/session_lifetime.py --cli target/release/pavo --report drill-b/check.jsonl --verify
```

| 复核结果 | 退出码 | 判断 |
|---|---:|---|
| `pass` | 0 | 满足本次请求和所选复核条件 |
| `fail`、`incomplete` 或无效报告 | 1 | 分别调查运行异常、缺少终态或报告与程序不符 |
| `insufficient` | 2 | 连续恢复本身完成，但不满足 `--require-24h` |
| `stopped` | 3 | 驱动看到了停止标记并完成收尾，未计入验收通过数 |

两种驱动收到标记并成功收尾时也返回 3，终态含 `stopReason="stop-file"`。即使最后一轮恰好跨过请求时长，只要驱动在写终态前的检查中已发现标记，就保留 `stopped`。连续恢复的 `completed24h` 始终为假，不能凭结束时间认定达标。单写进程和双读演练的 `elapsedSeconds` 只计到最后一次完整采样。复核不需要标记文件，也不接受把多份记录拼成一次长测。
