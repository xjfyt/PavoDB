# 逻辑迁移原型

> **维护提示** — 修改分片、字段映射、恢复规则或进程协议时更新
> **最后验证** — 2026-12-26

## 一、隔离验证

迁移包 v1 仅保留主键。遇到带有 `pavodb:constraints-v1` 标记的表，导出在读取数据前失败，避免丢失复合唯一键和必填约束。保留这些约束时用同版 `Database::copy_to` 做一致副本。

从仓库根目录启动。使用 Python 3.9+ 标准库，参考进程另需匹配版本的驱动。只在临时目录创建测试库，原版与候选均由独立进程打开。将 `kuzu` 换成 `ladybug` 可切换参考实现。只用候选自测时不可将结果登记为跨库兼容。

```bash
python3 -m unittest discover -s tools/migration
python3 tools/migration/roundtrip.py \
  --source-runner 'python3 tools/conformance/reference.py kuzu' \
  --runner target/debug/pavo-runner
```

`--runner` 与 `--source-runner` 各接收一条可信命令，以参数列表启动，不执行 shell 展开。Windows 可直接传 `target\debug\pavo-runner.exe`，单个已存在的 `.exe` 路径可以含空格。多参数命令请在传入值内用单引号或双引号包住带空格的片段。片段含单引号时用双引号包住整个片段。反斜杠按路径字符保留，不用于转义引号。Python 调用方可以用 `shlex.join` 生成命令。其他系统继续按 `shlex.split` 的 POSIX 规则拆分。

`roundtrip.py` 从原版建两张节点表和一张双端点关系表，含重复业务键分属不同节点表、两个完全相同的平行边、大整数、Unicode 和空值。导入候选并重开，重复恢复，再导回独立原版库。C32 校对候选的端点与重数，C31、C33 校对回导值与平行边，C34 破坏末片并核实写前拒绝，C35 核实失败后原件摘要。标准输出每个编号一个布尔值，出错即停止。只有 `true` 代表对应检查完成，`false` 包含未运行项，具体中断原因见标准错误。全部完成退出码为 0。

## 二、独立导入导出

输入只允许已关闭、来源明确且不依赖额外日志的单文件离线副本。工具会另复制到临时目录，原始路径不会传给驱动。事先核实版本与驱动。只指定受信任的进程命令、清单与独占的本地目录。

```bash
set -e
work=$(mktemp -d)
sha=$(python3 tools/migration/migrate.py export \
  --runner 'python3 tools/conformance/reference.py kuzu' \
  --source ./offline.kuzu --version 0.11.1 --bundle "$work/data")
python3 tools/migration/migrate.py import \
  --runner target/debug/pavo-runner --bundle "$work/data" \
  --sha256 "$sha" --directory "$work/import"
```

保存导出返回的清单 SHA-256。首次导入要求目标目录不存在，校验全部分片后才创建。成功只输出重开复核过的 `graph` 路径，不自动切换应用。中断后使用相同命令和摘要附加 `--resume`。禁止将未完成的工作目录交给其他写者。若恢复失败，保留现场并选择新的目录重新导入。

## 三、边界和成本

逻辑迁移不导入或导出知识专用表 `PavoKnowledgeMeta`、`PavoKnowledgeCommit`，即使只有一个表或尚无约束标记也拒绝。可信数据所有者使用[专用备份接口](../../crates/pavodb-knowledge/README.md)保留变更历史和权限。建好同目录下的 `pavo-knowledge`、`pavo-runner` 和 `pavodb-server` 后，可运行 `python tools/acceptance/ledger_hosts.py --bin-dir target/debug` 检查真实账本的撤权、宿主隔离和备份重开。

- `bundle.py` 按表和有向端点对拆分 UTF-8 JSONL，每片默认 512 行。清单 v1 保存来源摘要、声明版本、可取得的驱动版本、列序、主键、端点、片序、行数和摘要。每条边在本次导出中以片序和行序区分，跨库对比只按主键和属性多重集。
- `migrate.py` 只转移 NODE、REL、单列 INT64 或 STRING 主键、INT64、STRING、BOOL、有限 DOUBLE 与 JSON null。名称限 ASCII 字母开头的字母、数字和下划线。非空默认表达式及未知列类型拒绝导出。扩展、索引、额外约束、注释、物理标识等不迁移。
- 每片一个事务。进度由目标表实际提交的行还原。按行数确定完整前缀，再使用临时 SQLite 逐条抵消包含类型和端点的记录。部分分片、额外行、属性变化和不匹配清单均拒绝继续。确认丢失后可避免重插边。恢复与最终校验需全量扫描，额外临时磁盘与数据量同阶。
- 每次取 256 行，单个 JSONL 请求等待约 60 秒。驱动内部仍可能物化完整结果，受其行数、字节和时间预算限制。原型适用于小型合成图。表间有依赖时先建节点表，后建关系表。任何失败均不对原件执行写操作。
