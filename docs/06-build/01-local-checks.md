# 本地构建与验证

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`scripts/check-docs.py`、`tools/`
> **维护提示** — 工作区成员、构建工具或校验脚本改变时更新
> **最后验证** — 2026-12-27

## 一、集中检查

换机后请先看[跨系统验证与交接](02-platform-validation.md)，可在根目录用 `python3 scripts/check-platform.py` 生成验证报告。

[Git 属性](../../.gitattributes)把 `Cargo.lock`、随包 C 头文件和 TypeScript 客户端固定为 LF。已有工作区可能仍保留旧换行，可用 `git ls-files --eol Cargo.lock crates/pavodb-ffi/include/pavodb.h tools/typescript` 核对。交接时优先用干净检出构建。平台与核心报告读取锁文件原始字节，知识报告和预览清单按 LF 核对。摘要不同时保留原报告，逐字节检查差异后重新验证，勿直接替换摘要。

在根目录执行。推荐使用独立的 Python 虚拟环境，不继承全局站点包。测试涉及标准流的逐字节比对，若运行 `python -c "pass"` 就产生输出，先检查解释器启动配置。用于精确构造输出的[样本进程](../../tools/bench/test_limit_worker.py)使用 `-I -S`，实际运行器、计量脚本和参考库仍按各自的配置启动。

首次构建需要下载 Rust 依赖。默认 `cargo build --locked` 仅构建嵌入式项目及其命令行。全工作区额外包含 C 动态库、独立服务、JSONL、知识扩展与 Relate 对照，建议独立记录两种耗时。

```bash
cargo build --locked --workspace
cargo fmt --all --check
rustfmt --edition 2024 --check tools/bench/query_probe.rs tools/bench/index_probe.rs
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo test --locked -p pavodb --no-default-features
cargo clippy --locked -p pavodb --no-default-features --all-targets -- -D warnings
cargo test --locked -p pavodb-ffi -p pavodb-server --no-default-features
cargo clippy --locked -p pavodb-ffi -p pavodb-server --no-default-features --all-targets -- -D warnings
cargo doc --locked --workspace --no-deps
cargo tree --locked -p pavodb -e normal,build
python3 crates/pavodb-ffi/tests/smoke.py target/debug
# Windows 使用 MSVC 开发者控制台。固定版本参考包齐备时可追加 --wheels
python3 crates/pavodb-ffi/tests/coexist.py target/debug
python3 crates/pavodb-server/tests/smoke.py target/debug/pavodb-server
python3 scripts/check-docs.py
python3 scripts/test_check_docs.py
python3 scripts/test_check_platform.py
python3 scripts/test_starter.py
python3 -m unittest discover -s crates/pavodb-ffi/tests
python3 -m unittest discover -s tools/acceptance
python3 -m unittest discover -s tools/conformance
python3 -m unittest discover -s tools/migration
python3 -m unittest discover -s tools/bench
python3 -m unittest discover -s tools/python
python3 -m unittest discover -s tools/rdf
python3 -m unittest discover -s tools/mcp
node --test tools/typescript/pavodb.test.ts tools/typescript/disk.test.ts tools/typescript/import.test.ts
cargo run --locked --example indexed_search
python3 tools/bench/commit_crash.py --runner target/debug/pavo-runner
python3 prototypes/hosts/test_viewer.py --runner target/debug/pavo-runner
python3 tools/bench/bench.py --runner target/debug/pavo-runner --smoke
git diff --check
git diff --cached --check
```

另按[升级与回退手册](../05-maintenance/02-recovery.md)执行双路径恢复演练。`python3 tools/bench/recovery_drill.py --bin-dir target/debug --report recovery.json` 要求报告文件尚不存在。Linux 可另在私有内存盘上做[磁盘批写空间不足演练](../11-hosts/03-disk-session.md)，普通测试集不会执行写满操作。

[C 入口验证](../../crates/pavodb-ffi/README.md)需要 C11 编译器与 Python。服务验证使用临时令牌、文件与回环随机端口。另见[内核对照方法](../../tools/bench/README.md)和[实测边界](../08-progress/05-engine.md)。

### 1、按需磁盘与知识检索的补充回归

下列入口先验证精确预算、取消、重开、只读试导入和授权。大图复测另备[固定图工作目录](../../tools/bench/workload.md)，离线报告需[完整响应](../../tools/bench/profile-report.md)。供应商实验的两档输入与固定查询集见[检索回归](../04-modules/12-knowledge-search.md)。

```bash
cargo test --locked -p pavodb-storage maintenance::
cargo test --locked -p pavodb-storage --example sparse_audit
cargo test --locked -p pavodb --test snapshot_query --test import_batches --test import_series_cli --test cli
cargo test --locked -p pavodb --test disk_profile --test disk_profile_cli --test disk_import --test disk_import_cli
cargo test --locked -p pavodb-knowledge --test validation_qualified --test validation_paths --test validation_datetime --test validation_pattern --test refresh_index
cargo build --locked --release -p pavodb --example profile_sessions --example disk_import --example statement_cache
cargo build --locked --release -p pavodb-knowledge --example refresh_index
```

对[语句缓存](../../tools/bench/statement-cache.md)用同一份已关闭的合成图交替执行。对[稀疏邻接](../../tools/bench/README.md)先从基数 128 验证流程，再单独准备能触发批次路径的规模。两个驱动都要求新的报告路径。日期和容器特性另按[日期复核](../../tools/conformance/README.md)和 [M23 定点对照](../../tools/conformance/m23-boundaries.md)保留原分母。

### 2、可选的版本间性能对照

[版本探针](../../tools/bench/README.md)为每次提交单独解开源码、编译库和计时程序。要求两份可信的本地 Git 提交、两边已缓存的锁定依赖，以及提供 `tarfile.data_filter` 的 Python。下例适用于本轮源码。`reads.json` 保留四类内存查询每轮的耗时与计费，`indexes.json` 另核对两个版本构建的索引字节、交叉重开和搜索排名。两份报告都要求路径尚不存在。

```bash
out=$(mktemp -d)
python3 tools/bench/compare_queries.py --baseline 439673d --candidate HEAD --pairs 8 --report "$out/reads.json"
python3 tools/bench/compare_index.py --baseline d58983b --candidate HEAD --pairs 4 --report "$out/indexes.json"
```

计时对照不纳入通用通过数。比较[磁盘会话](../../tools/bench/workload.md)时另用相同的合成文件，保留程序和脚本的摘要、运行顺序及分项统计。对长时间运行的同一写进程，另按[恢复手册](../05-maintenance/02-recovery.md)运行单进程复用和独立复核。

## 二、原版与候选

按[差分工具](../../tools/conformance/README.md)在隔离环境安装两个指定版本。依次运行以下矩阵。报告写入全新目录，不能提交到仓库。只要存在一个未通过的测试，该次命令就返回非零，请查看所有报告。当前已知差异见[实测记录](../08-progress/04-m2-integration.md)。

```bash
reports=$(mktemp -d)
for ref in kuzu ladybug
do
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-runner --reference "$ref" --storage-tests --report "$reports/b-$ref.json"
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-runner --reference "$ref" --null-parameters --storage-tests --report "$reports/null-$ref.json"
  .local/oracle/bin/python tools/conformance/expressions.py --runner target/debug/pavo-runner --reference "$ref" --report "$reports/expressions-$ref.json"
  .local/oracle/bin/python tools/conformance/expressions.py --suite conditional --runner target/debug/pavo-runner --reference "$ref" --report "$reports/conditional-$ref.json"
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-relate --reference "$ref" --report "$reports/a-$ref.json"
done
```

独立验收按[核心与扩展清单](03-core-acceptance.md)和[外部语料说明](../../tools/semantics/README.md)分别运行。语义比较器的单元测试需上文所述的固定 RDFLib 环境。

```bash
python3 -m unittest discover -s tools/semantics
python3 tools/acceptance/run_core.py --bin-dir target/debug --report "$reports/core.json"
python3 tools/semantics/run_knowledge.py --report "$reports/knowledge.json"
```

## 三、范围

文档检查覆盖根入口、开发指引、正式目录、原型、crate 和工具 README 的本地链接和编号，不能验证外网链接和行为。另有[浏览器交互脚本](../../prototypes/hosts/README.md)、[较大合成图基准](../../tools/bench/README.md)与[跨库往返](../../tools/migration/README.md)。本地测试不代表其他平台、远程 CI 或发行二进制已通过。

## 四、首个预览包

[Preview build](../../.github/workflows/preview.yml) 仅手动触发。Windows x64 与 Ubuntu x86_64 在编译前先运行[验收清单检查](../../tools/acceptance/test_registry.py)，核对固定断言来源。新增客户端用例应放在独立测试文件中，例如 [TypeScript 写入回归](../../tools/typescript/disk.test.ts)。编译前还核对合成归档、格式断言、配对计量、缓存和恢复报告的回归用例。清单检查通过后再跑默认工作区、稀疏审计示例、[格式矩阵](../../scripts/check_formats.py)、单进程写入、双进程读与停止回归、双客户端单元与批写故障测试、[六入口整数与重名字段复验](../../tools/conformance/check_json_boundaries.py)、恢复演练及独立核对的短测，随后上传 CI 构建产物。完整 200 项核心验收另跑。

任务只有仓库读取权限，不会创建标签、发布 Release 或上传注册表。在本机可对空输出目录执行下列命令。使用 Python 3.11 及以上，第三方声明按锁定依赖收集。Oxigraph 两个包未内附声明，脚本校验随仓保存的[固定上游 MIT 声明](../../scripts/Oxigraph-LICENSE-MIT.txt)及源提交，可离线打包。

```bash
python3 scripts/check-platform.py --release --preserve-binaries artifacts/candidate
cargo build --locked --release -p pavodb-storage --example compatibility_fixtures
# Windows 可执行文件加 .exe。示例使用默认 Cargo 目标目录，报告均须使用新路径。
bin=artifacts/candidate/release
python3 scripts/check_formats.py --cli "$bin/pavo" --fixtures target/release/examples/compatibility_fixtures --report artifacts/formats.json
python3 tools/python/check_disk_clients.py --check-import-series --cli "$bin/pavo"
python3 tools/conformance/check_json_boundaries.py --bin-dir "$bin"
python3 tools/bench/compare_retrieval.py --cli "$bin/pavo" --report artifacts/retrieval.json
python3 scripts/package-preview.py --check-clients --revision "$(git rev-parse HEAD)" \
  --bin-dir "$bin" --platform-report artifacts/candidate/platform.json \
  --companion-report artifacts/candidate/companions.json
```

本机示例先做[完整平台检查](02-platform-validation.md)并保留候选。已有同一份候选时，从 `cargo build` 生成格式夹具开始。需要先跑[核心验收](03-core-acceptance.md)时，也使用该副本。双客户端与[精确检索](../../tools/bench/README.md)均以这份 CLI 为准。

- 打包时指定 `--platform-report`，脚本要求同系统、架构、提交和锁文件的干净发布构建通过全部 16 项。打包目录中的 CLI、运行器、服务及动态库都须与报告同名且 SHA-256 相同。在 Git 工作区还会检查当前提交和工作树。无 Git 元数据的源码目录只能核对声明的提交，需另行确认来源。
- 脚本同时核对平台报告旁已有的 `companions.json`。示例显式指定 `--companion-report`，配套报告缺失时也会拒绝。单独使用该选项只核对配套文件摘要。若显式指定其他报告，两份都须相符。两个参数都省略时仍可独立打包。
- 版本核对直接运行暂存的 CLI。Linux 的系统临时目录禁止执行时，先把 `TMPDIR` 指到可执行的私有临时目录。请只对可信构建执行打包。收到外部归档时先做下述离线核对。
- 手动工作流和本机示例都启用 `--check-clients`，需要 Node.js 24+。脚本在压缩前从暂存目录执行[双客户端对照](../../tools/python/check_disk_clients.py)，含多批预览的新增、重复、拒绝与改正后重试，并确认输入和数据库字节未变。快照工具另查同名参数。检查失败时不创建本次归档，两个测试脚本不收入包内。省略此选项仍检查版本并回读归档。

[打包脚本](../../scripts/package-preview.py)只接受当前架构的默认 release 配置。使用已复核的干净源码，保持仓库版本、源码提交、锁文件和实际二进制一致。另跑核心与知识验收、千万边按需会话以及[连续恢复](../05-maintenance/02-recovery.md)，分别记录平台、运行时长和差异。工作区测试会重新编译部分可执行文件，先冻结候选，再以副本验收。Windows 程序使用 `.exe`，Linux 另核对实际引用的 glibc 符号。

在带[离线核对工具](../../scripts/check_preview.py)的可信源码目录中，用独立取得的外层 SHA-256 和完整提交复查收到的包。Python 3.11 及以上可在任一平台核对两种归档，版本、锁定工具链、锁文件及默认包清单应与目标构建一致。

```bash
python3 -m unittest discover -s scripts -p test_check_preview.py
python3 scripts/check_preview.py "$ARCHIVE" --sha256 "$EXPECTED_SHA256" --revision "$SOURCE_COMMIT"
```

离线核对先查外层摘要，再查内部目录与普通文件集合、清单、版本、目标、构建配置、锁文件和逐文件摘要。Linux 还核对程序可执行位、归档结束块和 gzip 校验。成功返回 0，检查失败返回 1，参数或 Python 版本不符返回 2。工具不解包到磁盘、不启动待测程序，无法证明编译来源、签名或运行兼容性。使用同一待测包现算摘要填入参数无法核对交付身份。

发布前解开归档，逐个核对 `manifest.json`、程序摘要、动态库、Windows 导入库、头文件和客户端，运行版本、查询、双客户端和恢复测试。明确预览限制并生成外层 SHA256SUMS。仅在授权后为相同源码提交创建 GitHub 预发布，上传两端包和摘要，下载后再核验一次。CI 重编译和本地实测包按摘要区分。
