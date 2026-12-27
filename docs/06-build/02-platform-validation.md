# 跨系统验证与交接

> **对应代码** — [平台检查](../../scripts/check-platform.py) · [脚本回归](../../scripts/test_check_platform.py) · [本地集中检查](01-local-checks.md)
> **维护提示** — 更换系统基线、原生工具链、二进制名或恢复判据时，同步更新命令和记录模板
> **最后验证** — 2026-12-28

## 一、换机后从这里开始

在目标机器的 PavoDB 仓库根目录操作。每台机器使用同一 Git 提交，分开验证本机生成的调试构建和发布构建。先记录系统实际版本、架构和卷类型。使用本地可写卷、普通用户、干净工作区和空闲临时空间，不接入业务数据。自动检查只需本机回环网络，Cargo 首次构建可能需要下载锁定的依赖。

| 环境 | 本轮状态 | 特别核对 |
|---|---|---|
| Windows x64 | [Windows 11 已复验](../08-progress/27-package-evidence.md)，Windows 10 待测 | MSVC、DLL 导出及搬移、NTFS 文件占用、中文路径、控制台进程组 |
| Linux x86_64 | [Ubuntu 与 AlmaLinux 8.10 用户空间已复验](../08-progress/27-package-evidence.md)。Linux 5.4 虚拟机仅查中断恢复。[Rocky 8 用户空间](../08-progress/10-platform-evidence.md)仅有此前候选记录 | 实际动态加载、文件锁、共享库搜索路径、SIGTERM 与中断恢复 |
| Linux arm64 | [交叉构建与模拟复验](../08-progress/27-package-evidence.md)，待实机验证 | 原生构建、指针宽度与 ABI、同一随机种子的查询结果 |
| macOS arm64 | 本轮待实机验证，历史记录见[实施台账](../08-progress/01-status.md) | 安装名、运行路径、只读文件及进程退出 |
| macOS Intel 或 macOS 12 最低目标 | 待实机验证 | 核对实际 CPU、系统版本和完整构建产物 |

最新一组[归档复验](../08-progress/27-package-evidence.md)对应 `a4b7233`。三套 x86_64 环境分别核对了平台清单、保留的发行程序和归档内文件。AlmaLinux 8.10 为 Ubuntu 宿主上的容器用户空间。ARM64 为 `c4842fc` 交叉构建与模拟运行的子集，后续客户端另行复验。表中的系统版本仅表示实际覆盖范围。

[路线图](../09-archive/plans/2026-12-19-roadmap.md)中的最低版本是验证目标。高版本机器上构建成功、交叉编译或模拟器执行不能代替目标系统的运行记录。Windows arm64、Linux musl 等其他组合若有需要另开记录，不沿用上表结论。

## 二、自动检查

准备 [Rust 固定工具链](../../rust-toolchain.toml)、rustfmt、Clippy、Git 和 Python 3.9+。脚本用 Python 标准库，不安装测试包或上传报告。依赖已缓存时可追加 `--offline`。不要设置交叉编译目标或全局强制目标。设置了 `CARGO_TARGET_DIR` 时脚本从该目录读取产物，否则使用仓库的 `target`。

给完整检查追加 `--preserve-binaries DIR`，可保留后续[核心验收](03-core-acceptance.md)与[预览打包](01-local-checks.md)使用的候选。选择不存在且位于 Cargo 目标目录之外的路径。该选项与 `--smoke-only` 互斥。两个构建配置须各用一个新目录。

- 全部 16 项成功后，脚本将程序复制到独立目录，核对 CLI、运行器、服务与动态库的报告摘要，最后才提供 `DIR/debug` 或 `DIR/release`。
- `DIR/platform.json` 保存原报告。另需一同交接 `DIR/companions.json`，其中记录知识程序和 Windows 导入库的副本摘要。它们没有单独通过平台检查，标记为 `platformChecked: false`。
- 如果文件被换掉、缺少配套文件或目标目录已被占用，命令返回非零。即使原始平台报告为 `PASS`，也不能据此认定副本保存成功。

### 1、Windows

使用与 Python 和 Rust 目标同架构的 **Visual Studio 开发者 PowerShell**，确认已启用 C++ 桌面工具与 C11 编译支持。保持真实控制台连接，HTTP 用例会向自己的服务进程组发出退出信号，不能以无控制台的后台任务代替。若本机仅有 Python 可执行文件，将 `py -3` 替换为 `python`。

```powershell
git rev-parse HEAD
git status --short
Get-Command cl.exe,dumpbin.exe,cargo.exe,rustc.exe
py -3 scripts/check-platform.py
$LASTEXITCODE
```

调试构建通过后再跑 `py -3 scripts/check-platform.py --release`。若 MSVC 或 DLL 加载报错，先核对 Rust host、开发者终端和 Python 位数。不要把 DLL 放进系统目录来掩盖依赖问题。若退出信号失败，记录终端类型、退出码、服务能否重新打开原测试文件。Python、TypeScript 与 MCP 的故障测试使用临时编译的 Rust 测试进程。Windows 和 Linux 均执行，详见[故障验收](03-core-acceptance.md)。

### 2、Linux 与 macOS

需要 C11 编译器、`nm`，macOS 另需 `otool`。Linux 可另用 `getconf GNU_LIBC_VERSION` 记录实际 glibc。macOS 可用 `sw_vers` 记录产品版本。

```bash
git rev-parse HEAD
git status --short
command -v cc nm cargo rustc
python3 scripts/check-platform.py
echo "$?"
```

调试构建通过后再跑 `python3 scripts/check-platform.py --release`。最低系统若无法安装构建工具，可先把可信的同架构发布产物及链接所需文件完整放入 `target/release`，执行 `python3 scripts/check-platform.py --release --smoke-only`，单独记录来源提交和原机文件摘要。此模式的 Python 故障夹具仍需要 `rustc`，不影响已构建 SDK 的常规使用。缺失的 C 工具、夹具编译器和未执行的构建检查不能记为通过。

Linux x86_64 需要兼容 glibc 2.28 时，在目标用户空间内编译并运行一遍完整检查。用 [ELF 版本需求检查](../../scripts/check_glibc.py)读取五个本机产物的 `.gnu.version_r`。需安装 GNU `readelf`。切换构建环境时使用独立目标目录，保留每个产物的摘要。

```bash
python3 scripts/test_check_glibc.py
python3 scripts/check_glibc.py --bin-dir target/release --maximum 2.28 --report glibc-requirements.json
```

检查范围为 `pavo`、`pavo-runner`、`pavodb-server`、`pavo-knowledge` 和 `libpavodb_ffi.so`。任一产物引入高于上限的符号版本返回 1。未发现超限但缺失文件、格式未知、读取中断或存在未识别版本需求时返回 2。全部满足返回 0。静态检查不覆盖其他依赖的间接版本要求、CPU 指令、内核和动态加载行为。将同一批产物另放到新系统时，通过 `CARGO_TARGET_DIR` 指向其上层目录，跑 `python3 scripts/check-platform.py --release --smoke-only` 和[知识副本往返](../../tools/semantics/README.md)并核对文件摘要。

### 3、读报告与重跑

每次在 `artifacts/platform/` 创建新 JSON。Rust 测试失败时额外提取最多四个标准测试名，避免后续目标的成功输出挤掉失败位置。具体原因仍须单独复跑对应目标。末行打印自动检查状态与相对路径。脚本只使用合成的临时数据库。控制台只显示失败诊断的末段，请在返回后检查退出码、是否存在新报告，以及下列字段。

- `platform` 记录源码提交、工作树是否有改动、锁文件摘要、系统和工具版本。值为 `null` 时另行补录。核对 `artifacts` 下 CLI、运行器、服务和动态库的 SHA-256。跨机搬运时对照源文件，独立编译的二进制可有不同摘要。
- `checks` 逐项记录命令参数、预期与实际退出码、耗时和失败原因。路径缩写 `$ROOT`、`$TARGET`、`$TMP`、`$HOME` 用于脱敏，临时数据在结束后删除。按整体命令复验，不复用失效的临时路径。日志尾部仍可能包含环境信息，分享前人工脱敏，报告不提交仓库。
- `automated=PASS` 退出 0，表示本次选择的自动项目均成功。`FAIL` 退出 1，检查失败项。`INCOMPLETE` 退出 2，检查 `BLOCKED` 的工具、产物或证据不足项。失败与缺项并存时总状态为 `FAIL`。异常终止、无新报告或参数错误均不可作为通过证据。`manual` 中各项始终为 `NOT_RUN`，由下节独立交接。
- 默认执行文档与脚本测试、格式、Clippy、工作区与无默认功能测试、构建和宿主检查。构建失败后禁止沿用旧产物。加 `--smoke-only` 仅消费已有产物，提交字段仅描述当前工作区。修复编译或源码问题后必须重新构建。
- 宿主检查覆盖文件名含空格与中文、UTF-8 数据和 CR/CRLF、排他新建、整批失败回滚、只读摘要不变、备份复制、v2 限额、按身份续读、索引标记、原件与副本按主键查询及拒绝写入、C11 与 ctypes、导出与搬移、HTTP、Python、查看器、JSONL 和进程中断。参考引擎、Node 客户端与完整差分矩阵另按[本地检查](01-local-checks.md)执行。

## 三、单独验收的项目

在可丢弃的虚拟机、容器或专用测试卷上执行。只保留合成夹具和脱敏结果。任何磁盘或电源故障实验均须隔离，禁止填满宿主系统盘或中断工作机器。

| 记录项 | 操作与要求 |
|---|---|
| `filesystem` | 在目标卷上用 [CLI](../11-hosts/00-overview.md) 创建小图，保持首个写进程打开。第二个写进程应被拒绝。退出首进程后用 `--existing` 重开，核对提交行数。单独验证无写权限目录、长路径和关闭后重命名。 |
| `capacity` | 先在空间充足的 64 位机器运行 `python3 tools/bench/on_demand.py --cli target/release/pavo --large`，Windows 使用 `py -3` 和 `target/release/pavo.exe`。该命令创建约 260 MiB 逻辑数据，检查按需读取、默认限额拒绝和完整重开。另在小容量隔离卷执行分批写入。记录限制值、失败阶段、已确认的最后一批和重开后的行数。超限提交不得留下部分节点或边。未知提交结果必须先重开核对，不能盲目重放。 |
| `process-memory` | 在有限内存环境运行[合成负载](../../tools/bench/README.md)，分别记录冷启动、暖查询、并发长读和批量提交的进程峰值、退出状态及恢复结果。区分查询预算拒绝、进程内存不足与宿主强制结束。 |
| `foreign-host` | 用相同源码在两台机器分别新建含 UTF-8、平行边和自环的小图。源端关闭后只交换合成副本，核对文件摘要，再用目标端 `--read-only` 打开，复查主键、属性、方向和边数。记录拒绝或差异，未获兼容承诺的原件禁止写入。 |
| `power-loss` | [提交中断脚本](../../tools/bench/commit_crash.py)只结束子进程。真实掉电另用可还原的隔离虚拟磁盘，记录写前、提交未确认、提交已确认三个时点。恢复后已确认提交必须存在，未确认提交只允许完整旧图或完整新图，检查双向邻接与后续写入。 |

[独立 Cypher 对照](../../tools/conformance/README.md)的 13 组用例可单独跑。Windows x64 实测见[平台记录](../08-progress/10-platform-evidence.md)，macOS arm64 记录见[磁盘查询与差分](../08-progress/08-disk-cypher.md)。换机重跑需要本机独立空库 `pavotest`、官方驱动与 `--neo4j-local`，按该文第四节执行。请保留报告中的两端版本和逐例差异。这组语言对照使用本机运行器。连接 PavoDB 服务须单独执行 [Bolt 5.4 客户端验证](../11-hosts/02-bolt.md)。

[官方 M23 语料](../../tools/conformance/TCK.md)按实际执行、失败和跳过分开登记。可另跑 [Bolt 驱动探针](../../tools/conformance/BOLT.md)核验参考端。大库脚本现额外核对持久化索引、磁盘与完整查询的计数、主键文本和两条平行边的单跳重数。使用 [v2 交替读写脚本](../../prototypes/storage/INDEX.md)在目标机复查旧写者使索引失效、新写者重建。

合成图三档规模、常驻并发失败与按需点写测量见[负载报告](../08-progress/11-workload-results.md)。此外按需复验[动态库共存](../../crates/pavodb-ffi/README.md)的 `--wheels`，不要用它代替两个上游静态库一起链接的验证。

## 四、隔离掉电与空间耗尽

Linux x86_64 可在普通用户下运行[虚拟机脚本](../../tools/bench/guest_recovery.py)，只使用可信的本地内核、静态 BusyBox 和同平台候选二进制。内核须内建 ext4、devtmpfs 与 virtio PCI 支持。默认要求内建 virtio-blk。宿主需要 QEMU TCG、mkfs.ext4，默认还需 ldd。若发行版未配置默认固件路径，传入 `--bios` 和 `--qemu-data`。示例中所有路径由操作者指定。

```bash
python3 tools/bench/guest_recovery.py --qemu "$(command -v qemu-system-x86_64)" \
  --kernel "$kernel" --busybox "$busybox" --cli target/release/pavo \
  --runner target/release/pavo-runner --report "$work/power.json"
```

对没有内建 virtio-blk 的内核，用 `--virtio-blk` 指向来自同一内核版本和架构的未压缩 `virtio_blk.ko`。初始化脚本只在客机内加载该文件，所需前置驱动仍须内建。使用的静态 BusyBox 需提供 `insmod`。

默认用宿主的 `ldd` 解析两个受信程序。若要核对另一套 x86_64 glibc 运行库，先在目标用户空间用 `ldd` 确认两份程序的完整依赖。将同版的 `ld-linux-x86-64.so.2`、`libc.so.6` 和其他所需库按加载文件名复制为普通文件，单独放入空目录。将该目录传给 `--guest-lib64` 后，脚本只将这些库放入客机 `/lib64`，不再用宿主库补全。目录内禁止符号链接、子目录和无关文件。缺库或版本不合可能导致客机程序无法启动。

```bash
python3 tools/bench/guest_recovery.py --qemu "$(command -v qemu-system-x86_64)" \
  --kernel "$kernel" --busybox "$busybox" --virtio-blk "$module" \
  --guest-lib64 "$runtime" --cli "$bin/pavo" --runner "$bin/pavo-runner" \
  --report "$work/older-kernel.json"
```

结果中的 `guestFilesSha256` 记录写入客机初始内存盘的脚本、程序、库和可选驱动的实际字节摘要。恢复核对按解码后的字段名拒绝重复键，并区分整数、浮点数与布尔值。

每项独占全新 96 MiB ext4 文件。虚拟机无网络、共享文件系统或物理磁盘透传。提交前、提交请求已发但未读答复、已读成功答复时，由父进程分别强制结束虚拟机，再从同一磁盘重启。未读答复不证明特定同步点已经执行。另在虚拟机内写满测试盘，要求出现 ENOSPC，释放填充文件后重开。逐项核对节点版本、端点、自环、平行边、索引、再次写入和磁盘点查。报告的启动与重启耗时含虚拟机启动及脚本执行。这项证据不涵盖宿主掉电、设备缓存故障或其他系统。

## 五、交接记录模板

每个系统和架构分别记录。首次失败的日志与修复后的报告分开保存，无法执行写明原因。

```text
日期、时区、系统版本、CPU、卷类型
源码提交、工作树状态、构建主机、Rust host、Python 位数
构建配置、锁文件与二进制摘要、自动报告文件名
自动检查结果、失败或阻塞项目、实际退出码
人工项目、操作、预期、实际、证据位置
未验证项、复现步骤、后续处理
```
