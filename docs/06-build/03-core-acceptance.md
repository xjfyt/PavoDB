# 核心场景验收

> **对应代码** — [入口](../../tools/acceptance/run_core.py) · [冻结清单](../../tools/acceptance/core-v1.json) · [来源复核](../../tools/acceptance/registry.py)
> **维护提示** — 新增验收项或调整固定预期时单独评审版本、来源与分母。报告保留在隔离目录
> **最后验证** — 2026-12-27

## 一、固定范围

`core-v1` 落实[主计划](../09-archive/plans/2026-12-19-roadmap.md)中独立的 200 个核心场景。下表编号仅在本清单内有效。每项可有多个断言，任一必需断言缺失或失败都不能通过。

| 编号 | 分母 | 固定预期与观察点 |
|---|---:|---|
| [C01–C30](../../tools/acceptance/catalog_cases.py) | 30 | 表与端点内省、字段和标量类型、整数边界、时态开关 |
| [R01–R40](../../tools/acceptance/read_cases.py) | 40 | 分组、空值、量词、联合、分页、计划与流式中止 |
| [W01–W30](../../tools/acceptance/write_cases.py) | 30 | 更新、合并、删除、最终状态约束、批量写入 |
| [P01–P30](../../tools/acceptance/path_cases.py) | 30 | 方向、平行边、零跳、环路、最短路径和带权证据 |
| [T01–T25](../../tools/acceptance/recovery_cases.py) | 25 | 快照、提交、强制终止、异常恢复、索引修复和未知格式 |
| [M01–M20](../../tools/acceptance/migration_cases.py) | 20 | 双原版往返、分片、续传、拒绝降级和重开核对 |
| [H01–H25](../../tools/acceptance/host_cases.py) | 25 | 命令行、Python、TypeScript、C、只读浏览器、HTTP 和 Bolt |

本清单沿用部分已有场景的独立断言。M01–M05 要求 Kuzu 和 Ladybug 两套[迁移往返](../../tools/migration/roundtrip.py)都达到对应观察点。同次验收复用各自的完整往返过程。M06–M20 用[独立暂存库](../../tools/acceptance/migration_checks.py)验证。H25 汇总[官方驱动](../../tools/conformance/BOLT.md)的完整候选套件，仅占一个编号。原版差分矩阵、官方 M23、专用语义扩展各自计数，不可拼接通过率。

## 二、执行

离线复验前，在联网准备阶段运行 `cargo fetch --locked`，也可按实际目标指定 `--target`。例如 Ubuntu x86_64 使用 `cargo fetch --locked --target x86_64-unknown-linux-gnu`。只编译默认特性未必缓存了 C30 需要的时态依赖。若该场景报 `worker exit 101`，可运行 `cargo test --offline --locked --release -p pavodb --features temporal --test temporal` 区分构建缺项与断言失败，随后重新执行完整清单。

在仓库根目录操作。先按[平台检查](02-platform-validation.md)准备本机 Rust 工具链、C11 编译器及可写的临时空间。Windows 使用 x64 MSVC 开发者控制台并保留共享控制台供服务接收退出事件。Linux 准备 `cc` 与 `nm`。使用 Node.js 24 和装有三个指定包的同一个 Python 解释器。Windows 全量复验使用 Python 3.11.13。优先安装到独立虚拟环境。

```bash
python -m pip install --only-binary=:all: kuzu==0.11.1 ladybug==0.21.2 neo4j==6.0.3
cargo build --locked -j 2 -p pavodb -p pavodb-runner -p pavodb-server -p pavodb-ffi
python -m unittest discover -s tools/acceptance
python tools/acceptance/run_core.py --bin-dir target/debug --report core-local.json
```

报告路径必须位于可写的已有目录，文件不得已存在。将示例中的 `core-local.json` 替换为独立报告目录下的新文件，不要提交。默认构建需要分析能力，H25 指定的三项分析检查不可跳过。C29 和 C30 分别用默认配置和显式 `temporal` 特性执行 Rust 测试。若验证发布配置，先在构建命令中加入 `--release`，再传 `--bin-dir target/release`。当目录末级名为 `release` 时，脚本也为具名 Rust 测试启用发布配置。此类测试由当前工作区的 Cargo 测试目标执行。JSONL、服务及动态库检查使用给定目录的二进制。

Linux 上先用同一个 Python 在两个独立进程中分别调用原版的原生接口。仅检查安装版本或导入顶层模块可能漏掉延迟加载的动态库。

```bash
python -c "from kuzu import Database; print(Database.get_version())"
python -c "from ladybug import Database; print(Database.get_version())"
```

M01 至 M05 遇到原版启动时关闭，且 H17 也失败时，先按[加载顺序测试](../../crates/pavodb-ffi/tests/coexist.py)分别核对两份原版。向该脚本传入实测包的原生程序目录并追加 `--wheels`。在 AlmaLinux 8.10、CPython 3.11 的一次验证中，Ladybug 0.21.2 的原生模块依赖 `libssl.so.3` 和 `libcrypto.so.3`，基础环境仅有 1.1。PavoDB 这次构建的五个 ELF 都没有这两项依赖。对照所需库放在独立测试环境，保留首次结果，补齐后重新跑全表，不修改冻结分母。

测试启动本机子进程和回环随机端口，仅对测试生成的数据库执行写入、破坏性夹具和中断。T21、T22、T25 会终止测试自己启动的进程。T25 比较发送前、发送后多个时间点、确认后三类结果，要求至少观察到一次未确认提交，重开后只能得到完整旧版或新版，再追加并只读复查。此项覆盖进程中断，断电和介质耗尽另行验证。

### 1、让两项检查使用同一组程序

切换 Cargo 特性或重新构建后，目录中的文件可能已被替换。需要将核心结果关联到某份[平台检查](../../scripts/check-platform.py)时，保留原报告，先验收再切换配置。也可把报告对应的程序复制到独立的 `debug` 或 `release` 目录，按实际构建配置命名。Windows 上还须同时复制配套的 `pavodb_ffi.dll.lib` 供 C 测试链接，平台报告未单列此导入库。DLL 存在但缺少配套导入库时，H16 与 H17 在调用编译器前即返回 `blocked` 并列出缺少的文件名。

核心清单还会执行 `cargo test`。若要逐字节保留整套产物，须将用于验收的程序副本与 Cargo 的构建目录分开。例如，将程序复制到 `artifacts/candidate/release`，仅在 `--bin-dir` 指向该目录。若此前为 `--smoke-only` 把 `CARGO_TARGET_DIR` 指向了 `artifacts/candidate`，运行核心清单前改回独立构建目录。以下示例中的 `platform.json` 指向平台检查打印的文件，`core.json` 须为未占用的新路径。

```bash
python tools/acceptance/run_core.py --bin-dir target/release --platform-report platform.json --report core.json
```

`--platform-report` 只接受同一系统、架构、提交、锁文件与构建配置的本地可信报告。要求平台报告为格式 1，工作区干净且自动检查通过。完整检查应有固定的 16 步，使用现有产物的 `--smoke-only` 应有固定的 8 步。每个步骤须恰好出现一次且通过。当前验收须能取得 Git 提交和修订，不能带已跟踪文件改动。分别比对 `pavo-runner`、`pavodb-server` 和 C 动态库的文件名和 SHA-256。省略此选项时，仍按原方式独立执行。

读取成功时，`platformReportSha256` 记录输入报告原始字节的摘要。匹配成功后 `platformSmokeOnly` 区分两类检查。若不匹配，`platformError` 给出原因，不启动用例，所选项均为 `blocked`，整体退出 1。部分选择匹配通过时仍是 `partial`。平台报告中的提交号取自运行检查时的仓库。`--smoke-only` 不证明现有程序由该提交构建，预览包还需先按[归档复核](01-local-checks.md)使用 `check_preview.py --revision` 核对来源。这里核对程序身份，不验证报告签名，也不把单独的 CLI、知识程序、当前工作区的 Rust 测试或手动项目计入这三份文件的比对。

## 三、判定和复验

[协议比较](../../tools/acceptance/runner_cases.py)逐条检查响应标识、列序、值类型、空结果、重复行、分页和事务标志。只有显式允许无序时按多重集比较。负例固定错误阶段，关键拒绝另核对诊断和后续状态。外部测试必须精确命中目标，检查结束状态和必要证据。零命中、跳过或空结果不能充当成功。

每份报告保留全部 200 个编号、七组分母、各项状态、失败原因或观测、运行耗时、平台、版本和摘要。候选二进制在执行前后分别核对，变化时相关成功项降为证据不足。未选中标为 `not-run`，缺依赖或来源不符标为 `blocked`，断言差异为 `difference`，未观察到指定边界为 `inconclusive`，超时和进程异常分别为 `timeout` 和 `error`。仅 200/200 且清单完整时退出 0。部分选择全部成功时退出 2，其他验收失败退出 1。单项排查示例如下。

```bash
python tools/acceptance/run_core.py --ids T25 M18 H25 --report core-recheck.json
python tools/acceptance/run_core.py --group C R --report core-read.json
```

M01 至 M05 共享每个原版的同一次往返。检查点在运行中依次写入，C32 先于 C31。中途失败时，未抵达的检查点同样计入失败，不代表发生了多次独立的数据差异。[往返验收器](../../tools/acceptance/migration_cases.py)仅从失败进程提取已知异常类型、系统错误编号、协议阶段或固定断言标签。没有可识别证据时保留未知原因。报告不复制原始命令行、临时路径和外部进程日志。故障需要单独复跑，不能自行重试并覆盖首次结果。

清单独立存储输入与预期的联合 SHA-256，编号和标题不参与内容去重。复用测试另锁定断言文件的摘要，文本仅统一 CRLF 与 LF。执行时复核总清单摘要、编号顺序、固定分母、唯一性和来源。需要扩展或替换时，保留旧版清单、预期与实测报告，单列新的版本、变化缘由及独立复核证据。验收器不按候选输出更新预期。不同操作系统、构建或候选摘要的结果分别记录。全部通过只说明本清单的具体覆盖，其他方言、最低系统版本、真实断电和发布放行仍需各自证据。

## 四、Windows 进程编码复验

### 1、HTTP 管道编码

中文 Windows 上 Python 3.11.13 的默认管道编码为 `cp936` 时，Rust 输出的本地化 UTF-8 错误曾导致 [HTTP 进程验证](../../crates/pavodb-server/tests/smoke.py)在检查拒绝打开缺失库时解码失败。该脚本显式以 UTF-8 读取服务输出。H23、H24、H25 共用此脚本。修复时仅更新其来源摘要及清单摘要，清单 SHA-256 从 `3a9276f6618e…` 变为 `322140b8426c…`。后续客户端测试文件也更新了来源摘要，见下一节。

在未设置 `PYTHONUTF8` 的原生中文控制台中运行以下命令。第一行记录环境，第二行应保留正常关停且显示 `HTTP smoke passed`。全量验收为 Python 子进程指定 UTF-8，仍须单独验证用户直接运行脚本的路径。

```powershell
python -c "import locale, os, sys; print(locale.getpreferredencoding(False), sys.flags.utf8_mode, os.getenv('PYTHONUTF8'))"
python crates/pavodb-server/tests/smoke.py target/debug/pavodb-server.exe
```

### 2、原版迁移夹具路径

M01 至 M05 的每次连接只打开一个合成文件。在 Windows 上，[原版启动器](../../tools/acceptance/reference_worker.py)将非 ASCII 绝对路径拆成父目录和固定文件名（`source`、`snapshot` 或 `graph`），仅在独立的原版子进程内进入父目录，把同一个文件的相对名交给[冻结驱动](../../tools/conformance/reference.py)。原版进程只尝试一次。ASCII 路径原样发送。候选程序、迁移主进程、其他平台及真实迁移工具的路径约定不变。两个原版在同一观察点均有差异时，记录双方各自的脱敏诊断。

Windows 11 x64、Python 3.11.13、Kuzu 0.11.1、Ladybug 0.21.2 和候选 `53da8d5` 的对照结果如下。各环境单独创建临时目录。每格为每个原版通过的观察点数，两个原版结果相同。

| 临时目录示例 | 直接传绝对路径 | 原版启动器 |
|---|---:|---:|
| `abc`、`abc def` | 各 5/5 | 各 5/5 |
| `中文`、`中文 样本` | 各 0/5 | 各 5/5 |
| `🦚` | 0/5 | 0/5 |

单独对原版发送 `open` 可复现中文绝对路径打开失败。上述验证覆盖在中文临时目录内读写合成夹具，不能推及原版直接打开任意 Unicode 路径。含 `🦚` 的工作目录仍触发原版字符映射错误。若需单独复验，保留原报告，在新进程中把 `TMPDIR` 指向已有的可写 ASCII 绝对目录，再用新报告名执行下列命令。该设置只供隔离诊断。新结果只证明所选临时目录下的往返。

```bash
python tools/acceptance/run_core.py --bin-dir target/release --group M --report core-migration.json
```

迁移组独立复验中，ASCII 与带空格的中文目录各 20/20，含 `🦚` 的目录 15/20，单独指定 ASCII `TMPDIR` 后 20/20。其余 180 项均未选中。上述路径错误发生在 C32 之前，无法解释[首次 Ladybug 验收记录](../08-progress/10-platform-evidence.md)中已通过 C32 的场景。

## 五、客户端故障专项

[故障程序](../../tools/acceptance/fixtures/fault_runner.rs)仅由测试调用仓库工具链中的 `rustc` 编译到临时目录。Python、TypeScript 分别验证子进程超时退出、响应编号不符和提交应答丢失。MCP 验证取消通知后锁已释放、服务仍能响应且不会发出迟到结果。缺少编译器、目标没有实际运行或被跳过均不能计为通过。运行应用和 SDK 无需编译测试程序。

```bash
python tools/acceptance/sdk_faults.py --bin-dir target/debug --report sdk-faults-local.json
python tools/acceptance/run_core.py --ids H05 H06 H07 H08 H09 H10 H11 H12 H13 H14 H15 --report sdk-recheck.json
```

第一条命令为[独立七项报告](../../tools/acceptance/sdk_faults.py)，全部成功时退出 0。第二条复验 Python、TypeScript 两份测试源文件中的原有核心断言，全部选中项成功时按部分验收退出 2。新增故障用例不计入核心分母。两份测试源文件的内容变化后，核心清单 SHA-256 为 `913eb6f93f6831611dcdec92abb7ea3b9e5e6a89a9683942cdcdbeae2b9820ae`。两次更新均保留 200 个编号、标题、输入、预期、来源路径和分类分母。合并验证须使用同版来源与完整清单摘要。

在 CLI 和两份存储回归文件中追加记录上限、索引缺失与键错配测试后，已逐行复核原有断言仍在，更新三份来源摘要。该轮清单 SHA-256 为 `86c746aec823bec6c892aa7e3f94d7a8058c784b50cd5d81f97c386975a8129e`。核心 200 项的顺序、编号、标题、输入、预期和来源路径与上述版本逐项一致。追加的独立存储回归不计入核心分母。

Linux 上已存在文件的排他创建可能在读取标准输入前退出。H01 至 H03 共用的 [CLI 进程夹具](../../crates/pavodb/tests/cli.rs)先回收进程，分别要求正常退出码 0 或 1。只有预期失败、收到明确命令行诊断且写管道关闭时才允许输入未送完。新增大输入拒绝回归，不计入 200 项。仅更新一份来源摘要，全部场景及其他来源逐项相同。该轮清单 SHA-256 为 `cffc9d0284bc62299950ed1ca235bfb2243ed2660db0c8857051ffcd02747c33`。

Windows 上 Python 3.11 的单调时钟可能把 1 毫秒的提交中断间隔记为 0。T25 改用同一高精度计时器测量刷新和终止请求的间隔，提前唤醒时继续等待，同时保留总时限。仅更新 `bench.py` 与 `commit_crash.py` 两份来源摘要。全部 200 项的描述、输入、预期、断言路径与其他来源摘要一致。当前清单 SHA-256 为 `7f14524b255109429a932a4c5d970e694f65ec146758298fae3d8da3d00873d7`。

## 六、语义扩展单列

[knowledge-v1](../../tools/semantics/knowledge-v1.json) 的 SHA-256 为 `b19659e4b2b90ace6063179b845558e3ba3b44ab5eeb963e0ec90f2cfb0cd210`，只归一化 CRLF。执行[独立验收器](../../tools/semantics/run_knowledge.py)时记录提交号、锁文件摘要、各测试程序的字节摘要和每个用例的耗时。固定清单独立于核心 200 项，不抵消核心失败。变更输入、预期或断言时先保留旧清单和结果，逐项解释变化。

本组 38 项调用 12 个 Rust 集成测试程序。验收器从本次 Cargo 构建事件取得路径，`binaries` 记录清单实际引用的目标在运行前的字节摘要。早期记录可能还包含未用的目标。不能用预览包中 `pavo-knowledge` 的摘要替代测试程序的摘要。

执行结束后复查各目标。若程序已替换为不同字节或无法读取，仅将该目标原先的 `PASS` 记为 `INCOMPLETE`，保留原有 `FAIL`。以最终 JSON 和进程退出码为准。首尾核对无法发现中途替换又还原的情况。仍需为各构建隔离输出目录，按平台、提交和构建配置分别保留报告。

| 编号 | 数量 | 必须核对的事实 |
|---|---:|---|
| S01–S02 | 2 | 类型化身份、时间、无效主语与隐式撤回 |
| S03–S09 | 7 | 映射修订、撤回、角色、备份、预算、重开与损坏拒绝 |
| S10–S11 | 2 | 离线拒绝、跨进程导入复制 |
| S12–S16 | 5 | 词项、空白节点、双语词表与损失清单 |
| S17–S22 | 6 | 目标、值、路径、报告及影响集 |
| S23–S25 | 3 | 形状策略、事务回滚与规则切换 |
| S26–S31 | 6 | 证明、循环、预算、按图更新与跨范围重算 |
| S32–S35 | 4 | 词法、向量、社区、权限、持久化与过期 |
| S36 | 1 | 提交后应答前强制退出和幂等恢复 |
| S37–S38 | 2 | 供应商资格更正、双语术语库升级 |

另按[独立语义验证](../../tools/semantics/README.md)分别记录 RDF、SHACL 与外部实现差异。语义清单没有覆盖完整标准或任何对外多租户服务。
