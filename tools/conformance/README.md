# M1 差分与验收工具

> **维护提示** — 变更输入、对照版本或判定方式时更新
> **最后验证** — 2026-12-27

## 一、运行

`cases.py` 固定 40 个编号和 10 个核心项。候选进程与原版进程各自从空白临时库执行相同的 25 组 JSONL 请求。对照仅用于合成数据，引用的版本以 [Kuzu](https://pypi.org/project/kuzu/0.11.1/) 和 [Ladybug](https://pypi.org/project/ladybug/0.21.2/) 为准。基础工具用 Python 3.9+ 标准库。参考驱动需要能安装对应平台二进制包的 Python，建议使用独立 Python 3.11 环境。

```bash
python3 tools/conformance/test_conformance.py
python3 tools/conformance/run.py --runner target/debug/pavo-runner --direct-only
python3.11 -m venv .local/oracle
.local/oracle/bin/python -m pip install --only-binary=:all: kuzu==0.11.1 ladybug==0.21.2
.local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-runner --reference ladybug --storage-tests --report .local/b-ladybug.json
.local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-relate --reference kuzu --report .local/a-kuzu.json
```

可追加 `--cases C03 C13 C15` 局部复现。报告文件必须不存在。返回码 0 表示选中的用例通过，1 表示至少一项失败或未执行。每份报告保留全部 40 项，局部运行不能当作全量通过。未指定原版时只做独立预期断言，不能记为版本兼容。

## 二、两种参数约定

### 1、复核 C07

默认 `C07` 要求缺少主键参数在绑定阶段拒绝。附加 `--null-parameters` 时，直接查询组在候选 `open` 中设置 `missingParametersAsNull:true`，原版仍使用自身默认行为。`C07` 切换为独立预期，要求两个引擎均在约束阶段拒绝写入并保持零行，随后检查可空字段、`IS NULL` 和 `coalesce` 的缺参与显式空值。报告的 `directParameterPolicy` 和 `candidateOpen` 记录配置。此选项不会改变外部迁移、故障和宿主套件。不得合并两套结果或把一个阶段降格为另一阶段。

对 `CREATE (:V {id:$missing})`，默认 PavoDB 先报 `bind`，Kuzu 0.11.1 和 Ladybug 0.21.2 均报 `constraint`。双方都拒绝写入，随后计数均为 0。这是主矩阵中[严格模式 39/40 与显式兼容模式 40/40](../../docs/08-progress/04-m2-integration.md)的差异。控制台及报告的 `cases.C07.parameterCheck` 分别列出拒绝阶段及写后计数，缺失的证据记为 `?` 或 JSON null。下面两次局部复核只执行 C07，预期退出码依次为 1、0，另 39 项保持未运行。

```bash
out=$(mktemp -d)
.local/oracle/bin/python tools/conformance/run.py --runner target/release/pavo-runner --reference kuzu --cases C07 --report "$out/strict.json"
.local/oracle/bin/python tools/conformance/run.py --runner target/release/pavo-runner --reference kuzu --cases C07 --null-parameters --report "$out/null.json"
```

### 2、逐项检查参数与预编译

[参数探针](parameter_policies.py)的 `parameter-policies-v1` 单列 3 组正对照和 10 组边界序列，独立于 M1。每组在临时库中分别执行严格和兼容策略。PavoDB 走两条路径，`direct` 重发文本，`prepared` 调用一次 `prepare`，校验新进程的首个句柄为 1，用该句柄依次传入不同参数，最后释放。建表和写后复查始终使用文本。原版按[既有驱动](reference.py)直接执行相同请求一次，以同一组回复分别核对两套预期。这里没有测试原版的预编译接口。

```bash
out=$(mktemp -d)
python3 tools/conformance/parameter_policies.py --runner target/release/pavo-runner --report "$out/candidate.json"
uv run --offline --python 3.11 --with kuzu==0.11.1 --with ladybug==0.21.2 python tools/conformance/parameter_policies.py --runner target/release/pavo-runner --reference kuzu ladybug --report "$out/pair.json"
```

第二条命令需要本地已缓存的固定版本包，也可使用第一节的隔离环境。Windows 用新的本地报告路径和 `target/release/pavo-runner.exe`。仅运行候选且通过时返回 0。有任何差异、版本不符、执行失败或超时均返回非零。控制台逐组显示结果和首个差异。报告保留 `suiteSha256`、`runnerSha256`、`inputs`、`cases` 中的原始答复及 `reference.<引擎>.checks.<策略>.differences`。原版的 `complete` 只表示已取到版本确认和回复，逐项结果以 `checks` 为准。

Windows x64、Python 3.11.13 实测如下。三组正对照均通过，涵盖参数齐全、同一参数多次引用和显式 NULL 后重绑。两条候选路径也都满足各自的边界断言。下表摘录部分边界输入，略去别名和辅助列。缺参指没有传入对应键。兼容策略会把含缺参的整个表达式替换成 NULL，写入可空字段时可能清空已有值。

| 输入 | PavoDB 严格 | PavoDB 显式兼容 | Kuzu 0.11.1 | Ladybug 0.21.2 |
|---|---|---|---|---|
| `SET v.note=$x` 缺参，原值为 `saved` | `bind`，保留原值 | 清空 | 清空 | 清空 |
| `RETURN $x IS NULL` 缺参 | `bind` | NULL | NULL | NULL |
| `RETURN $x IS NULL` 显式传入 NULL | true | true | true | true |
| `RETURN $x,$y` 只传 `x=17` | `bind` | `[17,null]` | `[17,null]` | `bind` |
| `RETURN 7` 传入未使用的 `extra=42` | 7 | 7 | `bind` | 7 |
| `RETURN $x+$x` 显式传入 NULL | NULL | NULL | 空串 | 空串 |

### 3、其他表达式

[表达式探针](expressions.py) 默认单列 40 条 UNION 及函数用例。`--suite conditional` 独立比较 10 条 CASE、三值逻辑、IN 和大整数样例，不计入默认分母。Python 原版驱动对整型求和可能返回 Decimal，参考进程仅将标度为零且在 INT128 范围内的此类值无损转为 JSON 整数，未验证跨引擎原生列类型相同。每条比较列别名、值和多重集。候选或原版任一不满足预期就计为差异并以非零状态退出，包括原版没有的函数和参数形式。使用同一隔离环境运行。

```bash
out=$(mktemp -d)
python3 tools/conformance/run.py --runner target/debug/pavo-runner --reference ladybug --storage-tests --null-parameters --report "$out/null.json"
python3 tools/conformance/expressions.py --runner target/debug/pavo-runner --reference ladybug --report "$out/expressions.json"
```

### 4、核对本机程序的整数边界和重名字段

[跨接口复验](check_json_boundaries.py)只用 Python 3.9 及以上标准库，从仓库根目录调用。传入同一组可信的默认构建产物，也可以指定已核对的[预览包](../../docs/06-build/01-local-checks.md)内的 `bin`。服务只在回环地址启动，在 Windows 保留共享控制台。所有写入都在内存库或合成临时库中完成。

```bash
python3 tools/conformance/check_json_boundaries.py --bin-dir target/release
```

- CLI 内联参数和参数文件都核对 INT64 两端、数字字符串和显式浮点数。小于 `-9223372036854775808` 或大于 `18446744073709551615` 的整数字面量应在分派前被拒。可解码但超出 INT64 的整数用于普通查询时按绑定错误处理。
- JSONL 中的协议拒绝不得提交或撤销已开事务，绑定失败后写事务必须回滚。磁盘会话发生这两类错误后仍可查询。知识账本在请求解析时拒绝越界的批量上限。
- C 接口和 HTTP 各测试两类错误。查验失败批次的先前写入均未落库，之后的新事务仍能提交。

六个入口还用原始 JSON 复验嵌套对象中解码后同名的字段。命令行的内联参数与参数文件均须拒绝。JSONL 必须保留已开启的事务并允许后续有效查询与提交。磁盘会话须能继续读出原记录。知识命令拒绝重名限定词后核对文件字节和账本位置，再提交同一批次的合法版本。C 接口须使显式事务进入待回滚状态。HTTP 批次的第二条含重名字段时整批返回 400，第一条写入不可见。

六组各输出一行 `PASS`，遇到首个失败即非零退出。此工具不加载 Kuzu、Ladybug 或 Neo4j 驱动，不计入原版差分或冻结验收。

## 三、结果边界

- C01–22、C25–27 检查操作成败、负例阶段、查询列名与列序以及 JSON 值。无序行按含重复的多重集比较。保留原始回复。DDL 描述文本不参与比较。负例后的读操作检查副作用。C25 只覆盖同一进程关闭后再次打开。
- `reference.py kuzu` 与 `reference.py ladybug` 支持 JSONL 的 open、execute、fetch、begin、commit、rollback、cancel 和 close。按包版本及原生版本核验，标准错误保留诊断。错误阶段依据部分原版异常文本归类，未知异常保留为 execute。直接场景的结果分别对固定预期断言，原版若有差异，保留两份记录并阻止将该场景记为通过。
- C23、C24 需显式指定 `--storage-tests`，调用当前工作区路线 B 的两项 Rust 测试，要求本地源码和候选二进制来自同次构建。C28–30 调用故障工具，C31–35 需要指定原版才能调用往返工具，迁移中断后未认证的编号保留 blocked。C36–40 调用 HTTP 只读宿主用例。缺失外部入口记为 not-run。
- 当前 JSON 层可区分布尔、整数、浮点、字符串、空值和行重数。暂不验证原生数值位宽、复杂时态类型、所有错误分类、事务隔离级别或 openCypher 全集。报告可能包含本机错误路径，只存本地。

## 四、独立 Cypher 用例与可选 Neo4j 对照

[行为用例](cypher.py)用 13 组自编断言检查 openCypher 常用语义，独立于 M1 分母。覆盖 NULL、可选匹配、分组、含空值的分页、平行边和零跳到两跳路径、映射增量更新、删除属性与回滚。每组在 PavoDB 临时文件建表，显式事务内构造合成数据并检查读写结果，回滚后再次断言零节点。路径图无环，未覆盖重复使用同一条边的方言差异。这里未执行官方 TCK。

默认模式只需要 Python 标准库和已构建的候选进程。以下命令在仓库根目录使用，Windows 可将候选名写成 `target/debug/pavo-runner.exe`。

```bash
python3 tools/conformance/cypher.py --runner target/debug/pavo-runner --report cypher-local.json
```

要验证实际 Neo4j 行为，可在独立环境安装[官方 Python 驱动](https://neo4j.com/docs/python-manual/current/transactions/)。使用一次性的本机测试实例，预先提供名称为 `pavotest` 的独立空库和可读写该库的 `neo4j` 测试账号。不要使用生产实例、端口转发、真实数据、共享库或并发写入。仅为该次命令设置环境变量 `PAVO_NEO4J_TEST_PASSWORD`，不要把值放进命令行、报告或源码。工具不创建、清空或删除数据库。

```bash
python3 -m pip install 'neo4j>=5.26,<7'
python3 tools/conformance/cypher.py --runner target/debug/pavo-runner --neo4j-local --neo4j-port 7687 --report cypher-pair.json
```

- 仅传入 `--neo4j-local` 时才会启动[参考子进程](neo_local.py)。固定直连 `bolt://127.0.0.1`，默认端口 7687。每组向参考库发出语句前先在同一事务检查全库无节点。只有候选执行表定义，双方使用同一组合成数据和相同查询。参考端没有提交路径，每次显式回滚，再用新事务复核。回滚不保证收回 Neo4j 分配的内部标识或标签令牌。参考端超时、空库检查失败或异常中断时检查实例状态并丢弃测试实例。
- 两端按列名、列序、JSON 类型和行重数核对。排序用例另核对行序。报告记录运行器及输入摘要、候选完整步骤和两端答复。参考答复从合成数据开始编号，不含候选的打开、DDL、事务控制和关闭操作。连接成功后记录[驱动、服务器与协议版本](https://neo4j.com/docs/api/python-driver/current/api.html)。`complete` 仅表示完成参考执行，逐项状态以 `cases` 和 `counts` 为准。
- 报告路径须为新文件。默认通过标记为 `candidate-only`，参考标记为 `skipped`。显式对照要求双方都符合独立断言，只有该项可计为 `shared`。差异、参考包缺失、未提供密码、非空库或超时均返回非零。参考进程限时 120 秒。不要把仅候选通过记作 Neo4j 验证通过。此工具未验证 PavoDB 接受 Bolt 连接。

## 五、独立协议与官方语料

[K0 查询语义与差分复验](K0.md)汇总默认与时态运行器的 M23 原口径、容器扩展及 13 个专用套件共 115 项断言，列出实测差异和复验方法。

[语言探针](k0_cases.py)由 `expressions.py --suite language` 和 `cypher.py --suite language` 共用。前者需分别指定 Kuzu 和 Ladybug，后者可选独立回环 Neo4j。均需提供 `--runner` 和新建的 `--report` 路径。量词短路、NULL、映射和切片等断言独立于 40 项主矩阵和默认 13 组对照。差异仍产生非零退出码。

`--suite lists` 覆盖列表推导、拼接、排序和采样。采样只比较每个值均处于 [0, 1) 区间的断言。`--suite numeric` 验证八进制、十六进制和乘方结合顺序。

`--suite paths` 在三类对照中复用四节点、三关系的合成图，核对 NULL 起终点、平行边、可选匹配及命名路径。`--suite subqueries` 用同一图验证相关存在性、取反、计数与有界路径。每次检查回滚后图为空。

两者的 `--suite temporal` 使用[启用时态特性的运行器](../../prototypes/execution/TEMPORAL.md)，投影普通标量验证历法、亚秒、夏令时、时间戳与截断。另运行 `python3 tools/conformance/temporal_replay.py --runner target/release/pavo-runner --report "$work/temporal.json"`。该工具启动两个独立 Rust 进程，先在 Python 端核验导出的类型及完整 ISO 串，再以参数回导给第二个进程，逐值比较类型与精度。覆盖夏令时重叠的两个偏移和纪元前一纳秒。

[本地日期差复验](civil_differences.py)独立使用 Python 的公历日期和整数纳秒，年份 0 采用同为闰年的 2000 年映射。种子 12272026 生成 2,048 组无时区端点，交换方向后共 4,096 次查询。逐条核对完整月、完整日、经过的秒与纳秒余数以及分解后的期间。报告记录输入和预期行的联合摘要，使用新的报告路径。夏令时和带时区值仍由上述回放及 [Rust 测试](../../crates/pavodb/tests/duration.rs)覆盖。

```bash
python3 tools/conformance/civil_differences.py --runner target/release/pavo-runner --report "$work/civil.json"
```

- [Bolt 驱动验证](BOLT.md)分别检查隔离的 Neo4j 参考实例和本机 PavoDB 直连子集。独立登记协议、类型、事务、书签及范围限制，不合并两个分母。
- [openCypher M23 场景复验](TCK.md)从固定修订读取官方特性文件，单列执行、失败和未支持的前提或断言。它和本页自编用例使用不同的分母。
