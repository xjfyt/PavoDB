# 独立形状与数据校验

> **对应代码** — [形状编译](../../crates/pavodb-knowledge/src/validation/compile.rs) · [校验](../../crates/pavodb-knowledge/src/validation.rs) · [测试](../../crates/pavodb-knowledge/tests/validation.rs)
> **维护提示** — 扩展目标、路径、约束与结果字段时同步核对标准用例和独立实现
> **最后验证** — 2026-12-26

## 一、离线检查

`Shapes::compile` 接收一份形状图，`validate` 接收独立的数据图。二者均为默认图上的 RDF 词项，按集合而非同一事实的来源数计数。使用[本地命令](../../crates/pavodb-knowledge/README.md)时可直接传入两份 Turtle 文本。引擎成功运行仍须检查 `conforms`。所有严重度都进入结果，任一结果使 `conforms=false`。无法解析、不支持或预算耗尽会返回错误，不能作为校验通过使用。

```json
{"op":"validate","shapes":"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> sh:targetClass <urn:Person> ; sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .","data":"<urn:p> a <urn:Person> ."}
```

该样本的焦点为 `<urn:p>`，路径为正向 `<urn:name>`，组件为 `sh:MinCountConstraintComponent`，缺少对应值。报告保留严重度、来源形状、焦点、路径、组件和值。逆向路径标记 `inverse=true`。空白节点编号仅在当前文档内使用。

## 二、可用范围

- 支持显式目标节点、目标类、隐式类目标、指定谓词的主体或客体。类成员识别沿数据图的 `rdfs:subClassOf` 递归去重。支持节点形状、直接属性及单谓词逆向路径、停用形状和指定严重度。
- 默认编译、增量快照和账本重放沿用形状图的直接类型声明。已识别的形状只要直接声明为 `rdfs:Class` 即产生隐式目标。若形状图使用继承来的类型声明，建议显式写出 `sh:targetClass`，或使用下文的离线扩展模式。
- 支持最小和最大数量、类、六类节点种类、数据类型、固定值、枚举列表、最小和最大长度、语言范围和同语言唯一性。长度按 Unicode 字符计。整数和十进制值域支持包含或排除边界的上下限，按十进制数位比较。无法比较的值逐项报告。
- `sh:datatype` 限 string、integer、decimal、byte、boolean、date、dateTime、rdf:langString 和 rdf:HTML。[xsd:byte](https://www.w3.org/TR/xmlschema11-2/#byte) 要求显式类型、带可选正负号的十进制整数和 -128 至 127 的闭区间。日期限定无时区、四位非零年份的公历年月日。不能用这个日期子集验证带时区输入。IRI、字面量的词法和语言须符合[交换合同](09-rdf-skos.md)。
- [属性值集合比较](https://www.w3.org/TR/shacl/#EqualsConstraintComponent)使用 RDF 词项身份。`sh:equals` 对两侧独有的值分别报告，`sh:disjoint` 对交集逐值报告。节点形状取焦点本身作左侧值，属性形状按路径取值。右侧都从焦点沿指定谓词正向取值。同一参数的多个谓词分别检查。
- 属性形状的 [`sh:lessThan` 和 `sh:lessThanOrEquals`](https://www.w3.org/TR/shacl/#LessThanConstraintComponent) 对两个属性值集逐对比较。每个违反条件或无法比较的组合都单独报告左值，同一左值可出现多次。任一侧为空时没有待比较的组合。比较工作、词项解析与结果分配都消耗预算。
- [日期时间](https://www.w3.org/TR/xmlschema11-2/#dateTime)支持类型与上下限校验，使用四位公元年份、完整年月日及带秒的时间。可带小数秒和时区，时区限 `Z` 或不超过 14 小时的正负偏移。都有时区时按统一时间比较，都无时区时比较本地值。只有一方带时区且无法确定先后时按不可比报告。值域不受机器本地时区影响。
- [rdf:HTML](https://www.w3.org/TR/rdf11-concepts/#section-html) 仅核对精确的类型标识，接受 Unicode 字符串。不会解析、显示标记或判断 DOM 等价。
- [模式匹配](https://www.w3.org/TR/shacl/#PatternConstraintComponent)使用 `sh:pattern` 和可选的 `sh:flags`。按字面量词法或 IRI 文本匹配，空白节点总会违规。默认允许局部匹配，用锚点约束起止。只开放经检查的子集，`i` 采用 Unicode 简单大小写折叠，`s` 允许点号跨行。内联标志、反向引用、集合运算和未支持标志返回错误。见[模式约束回归](../../crates/pavodb-knowledge/tests/validation_pattern.rs)。
- `sh:lessThan` 和 `sh:lessThanOrEquals` 的[属性对比较](https://www.w3.org/TR/sparql11-query/#OperatorMapping)支持 integer、decimal 和 byte 之间的精确十进制数值、字符串之间的 Unicode 码点序、布尔值之间的假小于真。不同值域、这几类的错误词法、IRI、空白节点和带语言标签的字面量均不可比。实际比较的值对含有 dateTime 或浮点等不支持的类型时，整次校验报错。单值上下限另支持 dateTime，值与边界无法比较时逐项报告违规。
- [封闭节点形状](https://www.w3.org/TR/shacl/#ClosedConstraintComponent)用 `sh:closed true` 限制焦点的出边。允许的谓词来自 `sh:property` 声明的直接路径和可选的 `sh:ignoredProperties` IRI 列表。逆向路径不能放行同名正向谓词。每条额外出边报告实际谓词及客体。独立的忽略列表和属性形状上的 `sh:closed` 均明确拒绝。运行 `cargo test --locked -p pavodb-knowledge --test validation_properties` 复查增量、报告与提交拦截。
- [逻辑约束](https://www.w3.org/TR/shacl/#core-components-logical)逐值检查 `sh:and`、`sh:or`、`sh:xone` 和 `sh:not`。列表可包含同一形状图内的空白节点。`sh:xone` 按列表中的出现次数计数，须恰好有一项通过。空列表的 `and` 通过，`or` 与 `xone` 不通过。任何分支的执行错误、取消或资源耗尽都会中止整次检查。
- [限定计数](https://www.w3.org/TR/shacl/#QualifiedValueShapeConstraintComponent)在属性形状上指定 `sh:qualifiedValueShape` 和至少一个非负整数边界 `sh:qualifiedMinCount` 或 `sh:qualifiedMaxCount`。同一焦点的不同值分别检查，符合被引用形状的值各计一次。上下限共享计数，违反哪个边界就报告对应组件，保留外层位置和严重度，不附具体值。被引用的形状可以是节点形状或属性形状。属性形状只给出上下限或互斥标志、缺少 `sh:qualifiedValueShape` 时，编译报错。节点形状不能指定 `sh:qualifiedValueShape`，单独给出的限定上下限或互斥标志只检查参数类型，不产生限定计数约束。
- 开启 `sh:qualifiedValueShapesDisjoint` 后，从所有通过 `sh:property` 引用当前属性形状的父形状收集其各属性的限定形状，去掉当前限定形状并去重。还符合其中任一兄弟形状的值不计入。兄弟属性可以使用不同路径，也无须开启互斥。所有检查都须执行成功，不能用已确定的计数掩盖兄弟形状的错误。参见[限定计数的离线与提交检查](../../crates/pavodb-knowledge/tests/validation_qualified.rs)。
- [`sh:node`](https://www.w3.org/TR/shacl/#NodeConstraintComponent) 只引用节点形状。引用检查以当前值为焦点，忽略子形状的目标选择器。`sh:node` 与逻辑约束均只报告外层组件、路径、值和严重度。它们和限定计数在内部只记录子形状是否符合，省去临时违规列表。所有分支仍须执行，路径复制和结果的预算计费保持不变。
- `sh:property` 可逐层进入属性值，保留子形状自己的结果。多条路径到达同一子形状和同一值时，每条路径各报告一次。子形状如有独立目标，还会另作直接验证。
- 形状引用必须指向图中有明确声明、目标或约束的形状。停用形状在引用检查中视作通过。编译拒绝缺失引用、错误的节点或属性形状类型、循环引用和超过 16 个形状的嵌套链，根形状计入上限。运行 `cargo test --locked -p pavodb-knowledge --test validation_nested` 复查组合语义、报告重数与失败路径。
- 不接受跨图空白节点目标、命名图直接混检、任意 SPARQL 约束、脚本或未支持的 SHACL 谓词。标注消息不参与判定。该子集不覆盖完整 SHACL Core。运行 `cargo test --locked -p pavodb-knowledge --test validation` 复验。

形状图中孤立的路径表达式空白节点不会自行成为形状。合一文档中数据节点上的 `sh:nodeShape` 标注也不会引入新形状或新目标。形状经 `sh:path` 引用路径时才检查该路径的结构。路径构造或标注和显式形状类型、目标或约束混用时也会校验，不能借此隐藏错误。运行 `cargo test --locked -p pavodb-knowledge --lib validation::compile` 复查未使用的畸形路径及已引用路径的拒绝行为。

### 1、离线复合路径

默认的 `Shapes::compile`、增量快照和账本策略只接受直接谓词和单谓词逆向路径。需要检查[复合属性路径](https://www.w3.org/TR/shacl/#property-paths)时，使用 `Shapes::validate_with_paths` 一次性传入形状、数据和预算，或在离线 `validate` 请求中指定 `"complexPaths":true`。例如下例要求从部门沿任意多层上级关系找到至少一名负责人。

```json
{"op":"validate","complexPaths":true,"shapes":"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> sh:targetNode <urn:dept> ; sh:path ( [ sh:zeroOrMorePath <urn:parent> ] <urn:owner> ) ; sh:minCount 1 .","data":"<urn:dept> <urn:parent> <urn:office> ."}
```

该样本没有负责人，返回一条最小数量违规。Rust 报告类型为 `PathValidationReport`，结果项为 `PathViolation`。原有 `ValidationReport` 和 `Violation` 继续使用简单路径。复合表达式按树返回，不记录同一空白节点在多处复用的身份。对应的 `resultPath` 如下。

```json
{"sequence":[{"zeroOrMorePath":{"predicate":"<urn:parent>","inverse":false}},{"predicate":"<urn:owner>","inverse":false}]}
```

- `sequence` 沿列表顺序逐段取值，`alternativePath` 取各分支的并集。两种列表均须至少两项。单谓词保留原有 `predicate` 和 `inverse` 字段，复合逆向路径使用 `inversePath`，逆向序列同时反转顺序和方向。
- `zeroOrOnePath`、`zeroOrMorePath` 和 `oneOrMorePath` 分别表示零或一步、任意步和至少一步。零步包含起点。数据图允许环，重复到达同一值只计一次。报告保留路径嵌套、次序和重复步骤。封闭形状的允许列表只采用直接谓词。
- 路径表达式最多 16 层，包括根和末端谓词。出现 `rdf:first` 的列表头按序列解析，即使列表头另有 `sh:inversePath` 也不改变求值方向。拒绝列表环、表达式循环引用、缺失参数或多义的操作符节点。Turtle 的 `()` 与 IRI `rdf:nil` 在图中相同，直接用作路径时按谓词处理。解析、遍历、去重及报告复制都消耗同一预算。任何错误中止整次校验，不返回部分结果。

### 2、离线扩展模式的形状声明

`Shapes::validate_with_paths` 和 `"complexPaths":true` 同时启用[隐式类目标](https://www.w3.org/TR/shacl/#implicit-targetClass)的形状图继承规则，即使路径只有一步也适用。先在形状图里沿 `rdf:type` 和零条或多条 `rdfs:subClassOf` 边识别类型。形状须同时是 `sh:NodeShape` 或 `sh:PropertyShape` 的实例，以及 `rdfs:Class` 的实例，才会隐式选取数据图中的该类成员。隐式目标必须是 IRI。继承来的形状类型也参与编译检查，例如节点形状带 `sh:path` 会报错。

例如形状图中 `:Meta rdfs:subClassOf sh:NodeShape, rdfs:Class` 且 `:S a :Meta`，数据图中 `:x a :S`，则扩展模式会检查 `:x`。两个图独立求值，单在数据图中声明 `:Meta` 的父类不会使 `:S` 成为隐式目标。只有 `rdfs:Class` 声明和约束、没有相应形状类型的节点也不会自动选取类成员。启用扩展模式的结果不能替代账本策略的预检。

运行 `cargo test --locked -p pavodb-knowledge --lib --test validation_paths --test validation_qualified` 复查[路径、目标和账本重开](../../crates/pavodb-knowledge/tests/validation_paths.rs)、限定计数与内部检查的预算边界。

## 三、增量复核

用 `Shapes::baseline` 建立不可变校验快照。`ValidatedGraph::refresh` 接收下一份完整集合，检查新旧对称差涉及的主体和客体，覆盖直接路径、逆向路径以及基于谓词的动态目标。未受影响的违规项原样保留并重新排序。类型或子类关系变化时全检。形状图中含有逻辑约束、限定计数、`sh:node` 或属性形状再引用 `sh:property` 时，数据变化后也全检，以覆盖远端值改变及上游焦点消失。切换形状或视图规则时重新建立基线。增量只缩小逐目标约束检查，建立数据索引和识别目标仍会读入整图。预算失败或取消不会修改之前的结果。

语言唯一性以 W3C 的 `uniqueLang-002` 为准，只有词法形式为 true 的布尔词项激活检查。对照回归按各次插入、删除逆向边和修改类型后的全图结果逐项比较。

## 四、提交检查与预览

默认没有提交校验。为[账本](08-knowledge-journal.md)的 `Batch.validation` 指定从 1 递增的策略修订。每个 `profile` 指定 `mode`、默认图或单个命名图 IRI、独立形状四元组和可选[推理规则](10-inference.md)。未指定规则时用原始集合。写入用户需要对整座专属库有管理权限，不能将报告暴露给普通读者。

校验对象是批次结束时所有来源在 `recordedAt` 有效的陈述，包含私有来源。先按文档和修订隔离空白节点，再投影指定图。推理视图按指定规则从已选中的事实重算。每次真实提交重新检查，即使只有授权变更，也会处理有效期边界。不会在墙钟变化时自动触发，也不能据此宣称所有历史时点都符合当前形状。

- `Knowledge::preview` 或本地 `preview` 给出基准检查点、是否变化、能否提交及报告。预览不占用写者。实际提交会重新验证。
- `report` 允许保存违规批次并在回执中返回结果。`enforce` 遇到任何严重度的结果均拒绝整批。两种模式遇到预算不足、形状不支持、规则版本未知或修订冲突都会拒绝。重复提交相同事件不再写入，也不会生成新的报告。
- 政策、映射、陈述与授权在同一事务中提交。策略修改全检。显式 `profile:null` 关闭检查并保留历史。重开与复制均重放同一套检查。调用 `last_validation` 可查看最近一次已接受的报告。

例如下面的批次要求每个 Person 至少有一项 name。示例采用原始默认图，会返回报告。可先用 `preview` 检查，再把操作改为 `append`。

```json
{"op":"preview","path":"book.pavo","batch":{"id":"policy-1","recordedAt":2,"validation":{"revision":1,"profile":{"mode":"report","graph":null,"rules":null,"shapes":[{"subject":"<urn:S>","predicate":"<http://www.w3.org/ns/shacl#targetClass>","object":"<urn:Person>"},{"subject":"<urn:S>","predicate":"<http://www.w3.org/ns/shacl#property>","object":"<urn:P>"},{"subject":"<urn:P>","predicate":"<http://www.w3.org/ns/shacl#path>","object":"<urn:name>"},{"subject":"<urn:P>","predicate":"<http://www.w3.org/ns/shacl#minCount>","object":"\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>"}]}}}}
```
