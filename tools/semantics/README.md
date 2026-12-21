# 独立语义验证

> **维护提示** — 固定语料版本、引擎、断言或分母变更时同步检查原始报告
> **最后验证** — 2026-12-20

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

### 1、冻结清单外的独立检查

在同一环境中运行[补充工具](shacl_extended.py)，单独核对其余 51 项。工具固定排序后的用例标识摘要，原来的 47 项与 200 个核心场景保持不变。

```bash
python tools/semantics/shacl_extended.py --checkout "$fixtures/data-shapes" --cli target/release/pavo-knowledge --java "$JAVA_HOME/bin/java" --jena "$JENA_HOME" --report "$reports/shacl-extended.json"
```

检查器保留嵌套路径、列表次序、重复项与空白节点共享关系。每项都交给 PavoDB 处理，候选拒绝时仍比较 Jena 和 W3C。已支持的 27 项覆盖未引用的路径、封闭节点形状、属性值的集合与大小比较、`xsd:byte`、逻辑组合、节点形状及嵌套属性。包括重复引用 `node/xone-duplicate` 和共享子形状 `validation-reports/shared`。这些项目退回拒绝会按错误处理。其余 24 项的明确拒绝单列为 `unsupported`，涉及复合路径、限定计数、正则、`rdf:HTML`、`xsd:dateTime` 和复合示例。Jena 在 51 项中有 50 项符合 W3C 预期，`path/path-sequence-002` 的两条结果中，W3C 使用三段列表 `(p1 p2 p3)`，Jena 使用嵌套列表 `((p1 p2) p3)`。`jenaPathDiagnostic` 标出结构差异，比较时保留原结构。

退出码 1 表示存在差异、执行错误或清单不完整，当前三方对照会因上述路径差异返回 1。以 `--candidate-only` 替代 `--jena` 时只检查 W3C，当前返回 2，表示仍有未支持项且没有其他差异。只有所选对照的 51 项全部匹配才返回 0。

## 三、知识工作流与回归

[knowledge-v1](knowledge-v1.json) 冻结 38 个断言入口及共用测试源码。只依赖项目 Rust 工具链、Git 与 Python 标准库。RDF 和 SHACL 的外部语料不并入此清单。使用不同平台的独立报告目录，已有文件不会覆盖。

```bash
python tools/semantics/run_knowledge.py --release --report "$reports/knowledge-v1.json"
```

离线依赖已备齐时可加 `--offline`。脚本锁定 Cargo 依赖，编译前后及执行结束时核对清单和断言文件。每个用例单独执行对应测试二进制，精确匹配名称，并确认一项执行、一项通过、零项忽略。执行器无法构建、缺少进程或超时计为未完整执行。全部通过返回 0，观测到断言差异返回 1，清单无效或缺少必要证据返回 2。分组与摘要见[验收合同](../../docs/06-build/03-core-acceptance.md)。

## 四、跨系统知识副本往返

[往返工具](portable_book.py)使用本地合成账本。仅传输已正常关闭的 `graph.pavo` 和对应的 `receipt.json`，从来源机器取文件摘要，接收机器在打开前核对。禁止使用业务文件。每次指定一个不存在的输出目录和本机编译的 CLI。下面分别在甲机、乙机和甲机执行，随后交换机器角色另跑一轮。Windows 路径加 `.exe`。

```bash
python tools/semantics/portable_book.py seed --cli target/release/pavo-knowledge --output send
python tools/semantics/portable_book.py advance --cli target/release/pavo-knowledge --output next --source incoming.pavo --sha256 "$seed_sha256"
python tools/semantics/portable_book.py restore --cli target/release/pavo-knowledge --output recovered --source returned.pavo --sha256 "$next_sha256"
```

每一步在输出目录的 `receipt.json` 中记录文件相对路径、SHA-256、CLI 摘要和逻辑检查点。甲机重复导入公开与受限两个来源，交出序号 2 的一致副本。乙机在新副本上更正公开词条、收窄授权、撤回第二个来源，检查旧索引和旧检查点都无法提供当前结果。甲机从同样的初始批次重建备份，按单条变更追平，每条再重复投递。序号 5 的检查点及可见内容必须与乙机一致。核对中文命名图、语言标签、共享证据、子属性证明、检索、社区覆盖和受当前授权保护的历史视图。每个请求使用新进程，并验证接收的源文件未改变。

本测试单独记录，不修改 38 项清单。它验证已关闭副本和变更的互操作，不能据此在不同机器间同时挂载一个可写文件。
