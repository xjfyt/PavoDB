# 独立语义验证

> **维护提示** — 固定语料版本、引擎、断言或分母变更时同步检查原始报告
> **最后验证** — 2026-12-27

## 一、RDF 1.1

在仓库根目录构建 `cargo build --release --locked -p pavodb-knowledge`。单独准备 Python 3.11、`rdflib==7.2.1` 和 [W3C RDF Tests](https://github.com/w3c/rdf-tests/tree/ab6f47a1c81b1259d579233ec8be4afd35842e33) 的干净工作树，关闭换行转换并固定到该提交。套件只读本地文件，报告路径必须不存在。Windows 为程序加 `.exe`。

```bash
python -m unittest discover -s tools/semantics
python tools/semantics/rdf11.py --checkout "$fixtures/rdf-tests" --cli target/release/pavo-knowledge --report "$reports/rdf11.json"
```

按 RDF 1.1 目录的三个原始 manifest 枚举 70 个 N-Triples、87 个 N-Quads 和 313 个 Turtle 用例。正例必须成功，负例必须在解析阶段被拒绝，带预期图的用例还须验证图同构。语法正例只要求可解析。独立 RDFLib 结果按同构、双方拒绝、额外接受、额外拒绝和图差异分别记录，不能用某个实现的宽松解析替换语料的预期。语言标签忽略大小写，简单字符串与 xsd:string 同义，其他词法形式保留。N-Quads 以独立陈述节点编码四元组，保留图名、默认图与跨位置空白节点身份。

## 二、SHACL Core

固定 [W3C data-shapes](https://github.com/w3c/data-shapes/tree/41980211ea54266a7d882ecd82844e99ba3d8bc4) 干净工作树和 [Apache Jena 5.5.0](https://archive.apache.org/dist/jena/binaries/) 二进制目录。在本地使用 Java 21。使用与上一节相同的 Python 环境。

```bash
python tools/semantics/shacl_core.py --checkout "$fixtures/data-shapes" --cli target/release/pavo-knowledge --java "$JAVA_HOME/bin/java" --jena "$JENA_HOME" --report "$reports/shacl.json"
```

[清单](shacl_core.py)枚举七个 Core 目录的 98 项。固定 47 个约束、路径和目标样本，其他项记录分组与跳过原因。形状和数据文件按 manifest 分开读取。合一文件从形状图中移出预期报告，数据和 Jena 保持原样。逐项比较是否符合、报告条数、焦点、路径及方向、组件、值和严重度，以同构校验空白节点的共享关系。Jena 诊断单独走标准错误，不混入 Turtle。使用 `--candidate-only` 替代 `--jena` 只对照 W3C。

保留三方比较。标准预期和独立参考分别记数，任一不一致严格模式返回非零。已知 `property/uniqueLang-001` 的三条违规在 W3C 预期中没有具体值，Jena 另附三个值。诊断中的 `sameExceptValue` 只用于定位，不能免除差异。该工具不把跳过、报告对照或 RDF 样本合入 200 个核心场景。

两组检查都在本地报告的 `reports` 下分别保存已取得的 `expected`、`candidate`、`jena` 结果。一方拒绝或出错时仍保留另一方的独立对照。每条违规记录焦点、路径、组件、值和严重度，缺失的可选字段为 `null`。固定组用 `inverse:true` 标记逆向，用 `inverseNode` 指向路径空白节点。补充组直接在 `resultPath` 保存路径节点。两组都可从同一份结果的 `pathTriples` 追溯结构。空白节点编号只在各自结果中有效，比较仍以图同构为准。

检查使用未截断的完整报告，按 [`sh:conforms` 的定义](https://www.w3.org/TR/shacl/#conforms)核对标志与违规条数。候选的每个非空词项字段须给出一个完整词项，组件与严重度须为 IRI。无标记的文本、前缀名、多个词项和字面量后的多余文本都会报错。词项的数值词法、同一空白节点在多条违规间的共享关系都参与比较。

### 1、冻结清单外的独立检查

在同一环境中运行[补充工具](shacl_extended.py)，单独核对其余 51 项。工具固定排序后的用例标识摘要，原来的 47 项与 200 个核心场景保持不变。

```bash
python tools/semantics/shacl_extended.py --checkout "$fixtures/data-shapes" --cli target/release/pavo-knowledge --java "$JAVA_HOME/bin/java" --jena "$JENA_HOME" --report "$reports/shacl-extended.json"
```

补充工具为离线 `validate` 请求开启 `complexPaths`，检查[复合路径和继承的形状声明](../../docs/04-modules/11-validation.md)。固定 47 项仍使用默认请求。检查器将候选报告中的路径还原为 RDF 图，保留嵌套路径、列表次序和重复项，按图同构检查空白节点的共享关系。每项都交给 PavoDB 处理，候选拒绝时仍比较 Jena 和 W3C。

候选的 `ShapePath` 以树表示表达式，没有保存路径空白节点的共享身份。例如，`(_:inv _:inv)` 的两个位置指向同一个逆向路径节点。即使改名，仍共享该节点的参考图可以通过同构比较。候选报告会重建两个独立的逆向路径节点。即使取值相同，这种结构差异仍计为 `difference`。参见[共享路径与重复表达式的回归用例](test_shacl_reports.py)。

此前的 27 项覆盖未引用的路径、封闭节点形状、属性值的集合与大小比较、`xsd:byte`、逻辑组合、节点形状及嵌套属性，包括重复引用 `node/xone-duplicate` 和共享子形状 `validation-reports/shared`。此前明确拒绝的 24 项中，新增 4 项限定参数、11 项复合路径、5 项含模式约束的样本、2 项日期时间和 1 项含 `rdf:HTML` 的样本作为必检项。以上 50 项退回拒绝均计为错误。剩下的 `complex/shacl-shacl` 仅在明确拒绝未支持的功能时单列为 `unsupported`。必检项数量不代表实测匹配数。

已记录的独立对照中，Jena 有 50 项符合 W3C 预期。`path/path-sequence-002` 的两条结果中，W3C 使用三段列表 `(p1 p2 p3)`，Jena 使用嵌套列表 `((p1 p2) p3)`。`jenaPathDiagnostic` 标出结构差异，比较时保留原结构。[合成报告测试](test_shacl_reports.py)复查这项差异和 `uniqueLang-001` 的值差异，确保诊断不会把失败计为通过。

退出码 1 表示存在差异、执行错误或清单不完整，上述路径差异也会触发。以 `--candidate-only` 替代 `--jena` 时只检查 W3C。退出码 2 表示仍有未支持项且没有其他差异。只有所选对照的 51 项全部匹配才返回 0。

### 2、独立合成对照

[合成工具](shacl_controls.py)只使用脚本内的 10 组小图及手工约定的预期，沿用上述 Python、Java 和 Jena 版本。程序对每组输入分别调用真实 CLI 和 Jena，形状与数据分开保存，预期图只交给比较器。无需 W3C 工作树，结果不并入 47 项、51 项或知识清单。

```bash
python tools/semantics/shacl_controls.py --cli target/release/pavo-knowledge --java "$JAVA_HOME/bin/java" --jena "$JENA_HOME" --report "$reports/shacl-controls.json"
```

- 3 组逆向路径区分同一节点重复引用、两个独立的同形表达式，以及两条违规共用一个路径节点。合成预期保留输入中的共享关系。
- 4 组正向路径分别按三段平铺、左嵌套、右嵌套和反序检查。前三组到达同一 IRI 并违反字面量要求，反序没有到达值。复合路径显式开启 `complexPaths`。
- 3 组 `uniqueLang` 分别预期 0、1、2 条违规。每个重复的语言标签报一次，预期省略具体值。没有语言标签的文字不参与计数。

报告保留合成输入、预期、实际结果及路径三元组。前后核对 CLI、Java 启动程序和 Jena 库目录内各 JAR 的 SHA-256。两方各与合成预期严格比较，另以 `matchesJena` 记录相互对照。排除路径或值后的比较仅用于诊断。全部相符返回 0，完整执行且存在差异返回 1。任一方拒绝、执行错误或文件身份变化返回 2，优先于差异。单项失败仍记录另一方的观测。清单及模拟比较见[合成回归](test_shacl_controls.py)。

## 三、知识工作流与回归

[knowledge-v1](knowledge-v1.json) 冻结 38 个断言入口及共用测试源码。只依赖项目 Rust 工具链、Git 与 Python 标准库。RDF 和 SHACL 的外部语料不并入此清单。使用不同平台的独立报告目录，已有文件不会覆盖。

```bash
python tools/semantics/run_knowledge.py --release --report "$reports/knowledge-v1.json"
```

离线依赖已备齐时可加 `--offline`，仍会构建并执行测试。脚本锁定 Cargo 依赖，编译前后及执行结束时核对清单和断言文件。仅记录这 38 项所用测试程序的运行前摘要，结束时逐一复查。程序发生变化或无法读取时，该目标已通过的行改记为 `INCOMPLETE`，已有失败项保留。每个用例单独执行对应测试二进制，精确匹配名称，并确认一项执行、一项通过、零项忽略。执行器无法构建、缺少进程或超时计为未完整执行。全部通过返回 0，观测到断言差异返回 1，清单无效或缺少必要证据返回 2。分组与摘要见[验收合同](../../docs/06-build/03-core-acceptance.md)。

## 四、跨系统知识副本往返

[往返工具](portable_book.py)使用本地合成账本。仅传输已正常关闭的 `graph.pavo` 和对应的 `receipt.json`，从来源机器取文件摘要，接收机器在打开前核对。禁止使用业务文件。每次指定一个不存在的输出目录和本机编译的 CLI。下面分别在甲机、乙机和甲机执行，随后交换机器角色另跑一轮。Windows 路径加 `.exe`。

```bash
python tools/semantics/portable_book.py seed --cli target/release/pavo-knowledge --output send
python tools/semantics/portable_book.py advance --cli target/release/pavo-knowledge --output next --source incoming.pavo --sha256 "$seed_sha256"
python tools/semantics/portable_book.py restore --cli target/release/pavo-knowledge --output recovered --source returned.pavo --sha256 "$next_sha256"
```

每一步在输出目录的 `receipt.json` 中记录文件相对路径、SHA-256、CLI 摘要和逻辑检查点。甲机重复导入公开与受限两个来源，交出序号 2 的一致副本。乙机在新副本上更正公开词条、收窄授权、撤回第二个来源，检查旧索引和旧检查点都无法提供当前结果。甲机从同样的初始批次重建备份，按单条变更追平，每条再重复投递。序号 5 的检查点及可见内容必须与乙机一致。核对中文命名图、语言标签、共享证据、子属性证明、检索、社区覆盖和受当前授权保护的历史视图。每个请求使用新进程，并验证接收的源文件未改变。

本测试单独记录，不修改 38 项清单。它验证已关闭副本和变更的互操作，不能据此在不同机器间同时挂载一个可写文件。
