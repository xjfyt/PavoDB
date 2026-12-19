# 独立形状与数据校验

> **对应代码** — [形状编译](../../crates/pavodb-knowledge/src/validation/compile.rs) · [校验](../../crates/pavodb-knowledge/src/validation.rs) · [测试](../../crates/pavodb-knowledge/tests/validation.rs)
> **维护提示** — 扩展目标、路径、约束与结果字段时同步核对标准用例和独立实现
> **最后验证** — 2026-12-20

## 一、离线检查

`Shapes::compile` 接收一份形状图，`validate` 接收独立的数据图。二者均为默认图上的 RDF 词项，按集合而非同一事实的来源数计数。使用[本地命令](../../crates/pavodb-knowledge/README.md)时可直接传入两份 Turtle 文本。引擎成功运行仍须检查 `conforms`。所有严重度都进入结果，任一结果使 `conforms=false`。无法解析、不支持或预算耗尽会返回错误，不能作为校验通过使用。

```json
{"op":"validate","shapes":"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> sh:targetClass <urn:Person> ; sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .","data":"<urn:p> a <urn:Person> ."}
```

该样本的焦点为 `<urn:p>`，路径为正向 `<urn:name>`，组件为 `sh:MinCountConstraintComponent`，缺少对应值。报告保留严重度、来源形状、焦点、路径、组件和值。逆向路径标记 `inverse=true`。空白节点编号仅在当前文档内使用。

## 二、可用范围

- 支持显式目标节点、目标类、隐式类目标、指定谓词的主体或客体。类成员识别沿数据图的 `rdfs:subClassOf` 递归去重。支持节点形状、直接属性及单谓词逆向路径、停用形状和指定严重度。
- 支持最小和最大数量、类、六类节点种类、数据类型、固定值、枚举列表、最小和最大长度、语言范围和同语言唯一性。长度按 Unicode 字符计。整数和十进制值域支持包含或排除边界的上下限，按十进制数位比较。无法比较的值逐项报告。
- `sh:datatype` 限 string、integer、decimal、boolean、date 和 rdf:langString。日期限定无时区、四位非零年份的公历年月日。不能用这个日期子集验证带时区输入。IRI、字面量的词法和语言须符合[交换合同](09-rdf-skos.md)。
- 不接受跨图空白节点目标、命名图直接混检、复合路径、任意 SPARQL 约束、脚本或未支持的 SHACL 谓词。标注消息不参与判定。该子集不覆盖完整 SHACL Core。运行 `cargo test --locked -p pavodb-knowledge --test validation` 复验。

## 三、增量复核

用 `Shapes::baseline` 建立不可变校验快照。`ValidatedGraph::refresh` 接收下一份完整集合，检查新旧对称差涉及的主体和客体，覆盖直接路径、逆向路径以及基于谓词的动态目标。未受影响的违规项原样保留并重新排序。类型或子类关系变化时全检。切换形状或视图规则时重新建立基线。增量只缩小逐目标约束检查，建立数据索引和识别目标仍会读入整图。预算失败或取消不会修改之前的结果。

语言唯一性以 W3C 的 `uniqueLang-002` 为准，只有词法形式为 true 的布尔词项激活检查。对照回归按各次插入、删除逆向边和修改类型后的全图结果逐项比较。
