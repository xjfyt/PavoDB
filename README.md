# PavoDB

> **维护提示** — 当前能力、限制和运行命令变化时更新
> **最后验证** — 2026-12-28

**PavoDB is an experimental embedded property graph database written in Rust.** Use parameterized Cypher through Rust, the C ABI, a standalone CLI or a local HTTP or Bolt 5.4 server.

PavoDB 面向嵌入式图存储与独立数据库服务。当前为 **开发预览**，支持强类型节点与多端点关系、参数化 Cypher、只读 UNION、属性更新、显式事务和按记录持久化。内置 25 个图算法过程，并提供带证据的 GraphRAG 检索和本体检查。默认构建无需 C++ 图数据库、Python、前端或后台服务。

[文档中心](docs/README.md) · [命令行](docs/11-hosts/00-overview.md) · [Rust 接口](docs/10-developer-api/00-overview.md) · [查询范围](prototypes/language/README.md) · [跨平台实测](docs/08-progress/27-package-evidence.md) · [下一阶段](docs/09-archive/plans/2026-12-28-next-priorities.md)

## 一、运行一个图

使用预览包时，从可信渠道单独取得完整提交号和归档的 SHA-256。使用对应的可信源码和 Python 3.11 及以上版本[离线核对归档与包内文件](docs/06-build/01-local-checks.md)。解压后从包内运行 `bin/pavo --version` 和 `bin/pavo :memory: -c "RETURN 42 AS answer"`。Windows 使用 `.\bin\pavo.exe`。请使用同一归档或同一源码提交的客户端、程序、原生库和头文件。`pavo --version` 只显示包版本，无法区分同一预览版下的不同提交。

从源码构建时安装 Rust 1.98.1，在仓库根目录执行 `cargo run --locked --example cycle`。它建立一个两点环，查询长度为 1 至 3 的路径，输出 `[[1],[2],[2]]`。

下面用[文章与证据示例](examples/knowledge.cypher)在临时目录建库。示例有三篇文章，查询会返回两条引用关系。城市树木调查引用夏季气温记录，社区公园观察引用城市树木调查。最后一条按主键查第二篇文章，`rows` 应为 `[["夏季气温记录"]]`。在 `profile.operators` 中可看到 `PrimaryKeySeek` 和实际读取的一条节点记录。

### 1、Bash

```bash
cargo build --locked -p pavodb -p pavodb-runner
work=$(mktemp -d)
target/debug/pavo --create "$work/demo.pavo" < examples/knowledge.cypher
target/debug/pavo --read-only "$work/demo.pavo" -c 'MATCH (p:Paper)-[:Cites]->(q:Paper) RETURN p.name, q.name ORDER BY p.name'
target/debug/pavo --disk-query "$work/demo.pavo" --profile -c 'MATCH (p:Paper {id:2}) RETURN p.name'
```

### 2、Windows 上的 PowerShell 7

```powershell
cargo build --locked -p pavodb -p pavodb-runner
$work = Join-Path ([System.IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $work)
$db = Join-Path $work 'demo.pavo'
Get-Content -LiteralPath examples/knowledge.cypher -Encoding utf8 | .\target\debug\pavo.exe --create $db
.\target\debug\pavo.exe --read-only $db -c 'MATCH (p:Paper)-[:Cites]->(q:Paper) RETURN p.name, q.name ORDER BY p.name'
.\target\debug\pavo.exe --disk-query $db --profile -c 'MATCH (p:Paper {id:2}) RETURN p.name'
```

### 3、复用同一条点查

在上面的 Bash 终端运行 `target/debug/pavo --disk-session "$work/demo.pavo" --statement-cache`，或在 PowerShell 中运行 `.\target\debug\pavo.exe --disk-session $db --statement-cache`。在新会话逐行输入，等每行返回后再发下一行。每批结果都要用 `next` 确认。

```jsonl
{"op":"info"}
{"op":"query","query":"MATCH (p:Paper {id:$id}) RETURN p.name","params":{"id":2}}
{"op":"next"}
{"op":"query","query":"MATCH (p:Paper {id:$id}) RETURN p.name","params":{"id":1}}
{"op":"next"}
{"op":"info"}
```

依次读到“夏季气温记录”和“城市树木调查”。最后一条的 `statementCache` 应显示 `misses` 和 `hits` 各为 1。会话只复用语法树，每次都按参数读取数据。缓存默认关闭，语句原文可能保留到淘汰或退出。更多选项见[磁盘会话](docs/11-hosts/03-disk-session.md)。完成后关闭标准输入，Bash 按 Ctrl+D，Windows 控制台按 Ctrl+Z 后回车。

### 4、查看快照

以下命令使用 Bash。浏览器示例需要 Python 3.9+，打开终端输出的本机地址即可浏览快照。

```bash
python3 prototypes/hosts/viewer.py --ui viewer --runner target/debug/pavo-runner --database "$work/demo.pavo"
```

需要独立运行时，可将多行语句存为分号分隔的脚本，用 `pavo --atomic -f script.cypher database.pavo` 执行。下例只读重开上面的示例库。使用相同文件前请先结束浏览器示例。

```bash
target/debug/pavo --read-only "$work/demo.pavo" --format table -c ':tables'
target/debug/pavo --read-only "$work/demo.pavo" -c ':explain MATCH (p:Paper) RETURN count(*)'
cargo build --locked --release -p pavodb-ffi -p pavodb-server
```

## 二、分析与应用接入

用 `CALL pavo.procedures() RETURN *` 列出当前构建的只读过程。默认开启 `analytics`，Rust 消费项目可按需禁用默认特性。见[路径与中心性、社区、检索和本体](docs/04-modules/01-overview.md)。下例复用上面的示例库，最后一条独立建立内存图，展示从“树冠覆盖”找到两篇文章和证据。

```bash
echo 'CALL algo.pagerank() RETURN *' | target/debug/pavo "$work/demo.pavo"
python3 tools/python/graphrag.py --runner target/debug/pavo-runner
```

| 应用场景 | 入口 |
|---|---|
| 嵌入桌面或本地应用 | [Rust 接口](docs/10-developer-api/00-overview.md) · [C ABI](crates/pavodb-ffi/README.md) · [按需磁盘会话](docs/11-hosts/03-disk-session.md) |
| 按需查询已关闭的 v2 文件 | [磁盘 Cypher 子集](crates/pavodb/DISK_QUERY.md) · [主键与邻接索引](prototypes/storage/INDEX.md) · `pavo --disk-query database.pavo -c 'MATCH (n) RETURN count(*)'` |
| 查清开库和查询的耗时 | [单次查询的计划与实耗](crates/pavodb/DISK_QUERY.md) · [会话开库统计](docs/11-hosts/03-disk-session.md) · [生成本地离线报告](tools/bench/profile-report.md) |
| 迁移已有数据 | [逻辑迁移工具](tools/migration/README.md) · [可恢复导入](docs/10-developer-api/02-resumable-import.md) |
| 导入前核对一批变更 | [只读试导入](docs/10-developer-api/02-resumable-import.md) · `pavo --disk-import-preview database.pavo --source crm --sequence 1 --input batch.json` |
| 检查多批依赖与重放 | [常驻只读多批预览](docs/11-hosts/00-overview.md) · `pavo --import-series-preview database.pavo --source crm --input series.json` |
| 从现有客户端接入本地服务 | [Bolt 5.4 子集与授权](docs/11-hosts/02-bolt.md) · [HTTP 服务](docs/11-hosts/01-http.md) |
| 追溯知识、更正和撤回 | [独立账本命令](crates/pavodb-knowledge/README.md) · [来源及双时间](docs/04-modules/08-knowledge-journal.md) · [撤权与检索](docs/04-modules/12-knowledge-search.md) |
| 交换双语词表和核对质量 | [RDF 与 SKOS](docs/04-modules/09-rdf-skos.md) · [形状校验](docs/04-modules/11-validation.md) · [规则证明](docs/04-modules/10-inference.md) |
| 复验切换与回退 | [200 项核心与 38 项扩展](docs/06-build/03-core-acceptance.md) · [恢复演练](docs/05-maintenance/02-recovery.md) |
| 保存倒排表与 HNSW 索引 | [Rust 索引接口](docs/04-modules/07-indexed-search.md) · `cargo run --locked --example indexed_search` |
| 连接 Agent | [只读 MCP 服务](tools/mcp/README.md) · [Skill](skills/pavodb-integrate/SKILL.md) |
| 在脚本中使用 | [Python 标准库客户端](tools/python/README.md) · [Node.js 24+ TypeScript 客户端](tools/typescript/README.md) |
| 导入外部本体材料 | [RDF N-Triples 往返](tools/rdf/README.md) · [关系链与约束校验](docs/04-modules/06-ontology.md) |
| 按社区整理检索证据 | [rag.global 与 rag.context](docs/04-modules/05-rag.md) |

[接入 Skill](skills/pavodb-integrate/SKILL.md) 提供独立 Rust、Python 和 TypeScript 消费项目模板、数据库迁移、参数绑定和证据核对步骤。在本仓根目录执行以下命令可给当前用户安装链接。保留此检出，在支持 Skill 的新 Codex 会话中使用 `$pavodb-integrate`。

```bash
dest="${CODEX_HOME:-$HOME/.codex}/skills/pavodb-integrate"
mkdir -p "$(dirname "$dest")"
if [ ! -e "$dest" ] && [ ! -L "$dest" ]; then
  ln -s "$PWD/skills/pavodb-integrate" "$dest"
fi
```

## 三、使用边界

- 仅使用可丢弃的合成数据或离线副本。磁盘 v2 增量提交，单条值上限 8 MiB，逻辑值默认总计 256 MiB，64 位进程可显式设置至 4 GiB。常规查询仍需载入全图。按需读取 v2 文件可用 [RecordReader](docs/10-developer-api/00-overview.md)、`pavo --records` 或上表的 `--disk-query` 子集。旧版 v1 只读，可用 `pavo --copy SOURCE NEW_DIRECTORY` 复制到新格式。
- 按需试导入要求已有索引的 v2 文件，只检查一批新增数据。常驻预览最多连续试算 64 批、65,536 行。两者都不写原图或推进收据，命令行输入文件上限 4 MiB，每批最多 4,096 行。`--disk-query` 默认不开统计。加 `--profile` 返回当前执行的计划和实耗，加 `--profile --timing` 同时记录耗时。
- Kuzu 和 Ladybug 通过固定版本的独立进程做逻辑迁移。禁止将原生库文件直接交给 PavoDB 写入。没有通用 Cypher、ABI 或 Neo4j 兼容保证。
- [可选浏览器](prototypes/hosts/README.md) 面向可信单机，默认关闭。支持 PavoDB 模式的 AtlasGraph 检出可作[本地调试](docs/11-hosts/00-overview.md)，HTTP 与 Bolt 为两种独立启动模式，均只用于可信本地验证，暂不提供生产部署和集群保证。
- 版本 `0.1.0-preview.1` 面向开发试用。开发前请读[开发指引](AGENTS.md)、[检查命令](docs/06-build/01-local-checks.md)与[实施台账](docs/08-progress/01-status.md)。

## 四、核对版本与实测

| 目的 | 入口 |
|---|---|
| 核对候选与平台 | [发行页](https://github.com/xjfyt/PavoDB/releases) · [归档、平台与程序核对](docs/08-progress/27-package-evidence.md) · [前次平台与恢复](docs/08-progress/21-preview-validation.md) · [预览包、差分与恢复](docs/08-progress/17-preview-matrix.md) · [集成复验](docs/08-progress/19-integrated-preview.md) |
| 评估大图和检索 | [按需查询与试导入](docs/08-progress/15-query-and-import.md) · [检索与语义](docs/08-progress/16-retrieval-and-validation.md) · [开库、准备与分页](docs/08-progress/18-audit-and-pagination.md) |
| 评估按需点查与写入 | [文件保全、撤权与语义](docs/08-progress/20-storage-and-semantics.md) · [缓存与邻接审计](docs/08-progress/22-cache-and-audit.md) · [开库与整场耗时](docs/08-progress/23-session-comparisons.md) · [长测记录](docs/08-progress/24-endurance.md) · [快照、慢回执与中断](docs/08-progress/25-write-latency.md) |
| 评估导入与检索 | [试算内存、主键核对、近邻检索与社区刷新](docs/08-progress/26-import-and-search.md) · [复算操作](tools/bench/README.md) |
| 追溯演进 | [内核差异](docs/08-progress/05-engine.md) · [K0 至 K8](docs/08-progress/09-knowledge-roadmap.md) · [大图实测](docs/08-progress/11-workload-results.md) · [导入与推理](docs/08-progress/14-import-audit-and-inference.md) · [路线图](docs/09-archive/plans/2026-12-19-roadmap.md) |
