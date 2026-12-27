# openCypher M23 场景复验

> **对应代码** — [固定语料适配器](tck.py) · [合成回归](test_tck.py) · [结果比较](run.py)
> **维护提示** — 升级语料时重审所有步骤、展开数量和类型，更新校验值与跳过边界
> **最后验证** — 2026-12-27

## 一、证据边界

脚本在独立检出的 [openCypher 1.0.0-M23](https://github.com/opencypher/openCypher/tree/007895aff5f33097d67b2e48a0a2babd6bd18590/tck) 上读取真实场景。参考[官方 TCK 步骤与断言说明](https://github.com/opencypher/openCypher/blob/007895aff5f33097d67b2e48a0a2babd6bd18590/tck/README.adoc)独立实现有限适配。此工具未使用完整 Cucumber 解析器或 JVM TCK API，结果仅属于这个子集，不构成官方认证、Neo4j 差分或 Bolt 验收。

固定 Git 修订为 `007895aff5f33097d67b2e48a0a2babd6bd18590`。运行前还要检查 220 份特性的内容和相对路径。以 UTF-8 读取文件，将 CRLF 转成 LF，按相对 `tck/` 的 POSIX 路径排序。依次拼接路径字节、单个零字节与文件 SHA-256 的原始摘要，再计算总 SHA-256。每份报告保留全部 3897 个位置，包括 1339 个普通场景和 276 个大纲展开的 2558 个示例。仅有标题的文件没有场景。标签、背景或其他不支持的步骤均有明确跳过原因。

## 二、本地运行

在 PavoDB 根目录使用 Git、Python 3.9+ 和本机编译的运行器。初次检出需要网络，复验仅用本地文件。使用单独的空目录并保留上游原始许可及署名，不把上游语料或 JSON 报告加入仓库。

```bash
cargo build --locked --release -p pavodb-runner
python3 -m unittest discover -s tools/conformance -p test_tck.py
work=$(mktemp -d)
git clone --depth 1 --branch 1.0.0-M23 https://github.com/opencypher/openCypher.git "$work/openCypher"
python3 tools/conformance/tck.py --checkout "$work/openCypher" --runner target/release/pavo-runner --report "$work/m23.json"
```

Windows 可在 PowerShell 中用独立临时目录代替 `mktemp`，Python 用 `py -3`，二进制用 `target/release/pavo-runner.exe`。每次选择一个新的报告文件。若只复查一份特性，使用从 `features/` 起的精确相对路径。

```bash
python3 tools/conformance/tck.py --checkout "$work/openCypher" --runner target/release/pavo-runner --feature features/expressions/boolean/Boolean5.feature --report "$work/boolean.json"
```

- 退出 0 表示实际执行至少一项且执行项全部通过，仍需查看 `counts.skip`。退出 1 表示至少一项失败。退出 2 表示缺环境、来源验证失败、没有可运行的场景或报告不可写。检查是否产生新报告，保留先前失败证据。
- 用 `revision`、`corpusSha256`、`runnerSha256` 区分语料和二进制。按 `feature`、`line` 和 `exampleLine` 回查原文件，行号从 1 开始。普通场景的 `exampleLine` 为 `null`。已执行项记录展开后原查询的 `querySha256`。运行器在执行前后摘要不一致时终止。
- `total` 为完整分母，`executed` 为实际尝试数，`counts` 分列通过、失败、跳过。`skipReasons` 只记录每项首先遇到的限制，包括单文件复查时未选择的其他特性。失败项的 `stage` 对应主体查询的引擎阶段，返回表差异、进程退出、超时及协议问题见 `reason` 和可用的 `detail`。引擎拒绝查询也算失败。
- 格式 2 的 `categories` 按互斥原因分桶。`parse`、`bind`、`execute`、`resource`、`unsupported` 记录引擎拒绝。`wrong-result` 表示主体结果列或行与断言不符。`side-effects`、`protocol`、`exit`、`timeout` 分别记录目录核对、协议或事务状态、进程退出和超时问题。`not-adapted` 为适配器跳过，`pass` 为通过。
- 使用 `--baseline 旧报告.json` 逐位置核对修订、清单、特性筛选与查询摘要，格式 2 的 `fixtureSha256` 还覆盖参数、列名和期望结果。已尝试场景被跳过或输入断言变化时拒绝比较。报告中的 `baseline.transitions` 记录每类迁移，`baseline.regressions` 列出由通过变为失败的场景。
- 对启用 `temporal` 的运行器使用 `--temporal-values`。该模式在发出请求前按固定特性及场景编号把直接时态列的期望文本标为相应时态值，要求类型与 ISO 文本同时匹配。显式 `toString`、布尔及 NULL 列不转换。报告记为 `valueProfile=temporal-1`，基线也须用这一选项重放。历史未标类型的 `scalar` 报告不得直接对比。
- 另用 `--container-values` 追加列表和映射单元格，生成独立的 `containerProfile=lists-maps-1` 报告。该模式可与时态选项组合。将同一运行器、同一时态配置的未扩展报告作为基线，原有 2056 项的位置、查询、参数与断言摘要仍须相同。扩展报告也保留完整 3897 个位置。

## 三、适配范围

1. 接受空图或允许任意图的前置条件，后者每次也选空图。仅处理可选的具名标量参数、一条主体查询、带列名的有序或无序标量表断言和明确的零副作用要求。按大纲列替换占位符，保留查询中的换行、引号和运算符，不改写语句以迎合引擎。
2. 每个场景独占一个运行器进程和一个内存数据库，超时 10 秒。执行事务并提交，随后用 `CALL show_tables() RETURN *` 验证目录仍空。PavoDB 的持久实体必须隶属表，故在这个空图范围内可检验零副作用。允许实际无变化的写语句。对带已知初始实体的场景，该办法不足以检查属性、标签、节点和关系增减。
3. 本地断言接受空值、布尔、十进制整数、有限浮点和不含转义的单引号字符串。比较完整列名和顺序，值按 JSON 类型区分，浮点正负零相等。无序结果仍核对重复次数，有序结果逐行比较。响应须完整，事务状态符合预期。
4. 初始化查询、命名图、过程夹具、预期错误、非零变更、图实体的结果断言等仍待适配。新语法必须先补合成测试，不能根据 PavoDB 的输出调整预期或把执行失败改记为跳过。

## 四、容器值扩展

扩展模式只解析列表、以标识符为键的映射及前述标量，不执行单元格内的表达式。拒绝重复键、转义文本、非有限浮点、嵌套超过 64 层及未完全消费的输入。运行器仍执行原始查询并独立应用自身的语法与资源限制。

一般断言严格比较列表元素顺序，映射比较键和值，嵌套元素按 JSON 类型区分。只有上游明确要求忽略列表元素次序且断言是一行一列的扁平列表时，才比较有重数的元素集合。该规则独立于结果行次序并计入断言摘要。默认和扩展的报告必须分别保存。

```bash
python3 tools/conformance/tck.py --checkout "$work/openCypher" --runner target/release/pavo-runner --container-values --baseline "$work/m23.json" --report "$work/m23-containers.json"
```

同时启用时态与容器扩展后，使用[定点复核](m23-boundaries.md)核对完整报告、重放 34 项已适配差异，再执行逐位置编写的独立对照。独立对照的通过数不计入原报告。
