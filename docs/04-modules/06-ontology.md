# 本体推理与图约束

> **对应代码** — [入口与类层级](../../crates/pavodb-analytics/src/ontology.rs)、[关系闭包](../../crates/pavodb-analytics/src/ontology/infer.rs)、[约束检查](../../crates/pavodb-analytics/src/ontology/validate.rs)、[节点与边的属性约束](../../crates/pavodb-analytics/src/ontology/validate/property.rs)
> **维护提示** — 新增推理规则、证据格式、形状约束或预算策略时更新
> **最后验证** — 2026-12-19

## 一、输入与边界

四个过程在当前事务的有向投影上只读计算。可用 `nodeLabels`、`edgeLabels` 和 `asOf` 限制范围。过滤会同时改变可用的断言和验证对象，例如排除类型边后，校验仅能使用节点表名。调用前确认投影包含所有预期类型和关系。拒绝 `directed: false` 和 `weight`。

可直接调用 Rust 的 `Session::call`，或用 `CALL ontology.types($options) RETURN *` 传入参数对象。结果中的身份和证据均为该库的内部 ID。规则只对当前调用有效，不落盘、不回写、不拦截后续写入。仅实现下述有限规则，未提供 OWL、RDF 或 SHACL 的通用执行器。

## 二、类层级与实例类型

以下语句可在新库中逐句执行。第一个过程给出工程师的父类，第二个给出实例的直接和继承类型。

```cypher
CREATE NODE TABLE Concept(name STRING, PRIMARY KEY(name))
CREATE NODE TABLE Actor(name STRING, email STRING, PRIMARY KEY(name))
CREATE REL TABLE SUBCLASS_OF(FROM Concept TO Concept)
CREATE REL TABLE INSTANCE_OF(FROM Actor TO Concept)
CREATE (p:Concept {name:'Person'}), (e:Concept {name:'Engineer'}), (a:Actor {name:'Alice'})
MATCH (e:Concept {name:'Engineer'}), (p:Concept {name:'Person'}) CREATE (e)-[:SUBCLASS_OF]->(p)
MATCH (a:Actor {name:'Alice'}), (e:Concept {name:'Engineer'}) CREATE (a)-[:INSTANCE_OF]->(e)
CALL ontology.hierarchy() RETURN *
CALL ontology.types() RETURN *
```

- `ontology.hierarchy` 沿 `subClassOf` 指定的子类到父类关系求非空路径闭包，默认 `SUBCLASS_OF`。存在环时保留非空路径回到自身的结果。
- `ontology.types` 先走一条 `instanceOf` 关系，默认 `INSTANCE_OF`，再走零条或多条父类关系。两种关系名必须不同。
- 默认计算全部起点，可用 `source` 限定节点 ID 或业务键对象，如 `{"label":"Actor","key":"Alice"}`。结果列为 `source, classId, className, depth, evidence`。类名来自 `className` 指定的字符串字段，默认 `name`，无法读取时返回空值。按类节点身份去重，广度优先保留一条最短证据链。深度包含实例关系，证据按路径顺序列出边 ID。示例中 Alice 到 Engineer 和 Person 的深度分别为 1、2。

## 三、关系推导

在[文章图](../../examples/knowledge.cypher)上调用 `CALL ontology.infer($options) RETURN *`，将下列 JSON 作为参数。图中社区公园观察引用城市树木调查，后者引用夏季气温记录。规则显式假定引用关系具有传递性，仅用来演示间接引用。

```json
{
  "options": {
    "inverse": {"Cites": "CitedBy"},
    "transitive": ["Cites"],
    "includeAsserted": false
  }
}
```

`inverse` 指定互逆关系对，`symmetric` 为对称关系名数组，`transitive` 为传递关系名数组。至少指定一条规则。每种关系至多对应一种逆关系，对称关系的逆是自身。可推导库中尚未建表的逆关系。未配置的标签不参与计算。

结果列为 `source, relation, target, rule, evidence`。原有三元组先入队，后续规则不断补充新三元组直到没有新增。相同三元组只保留首次证明，忽略平行边及属性差异，证明未必是最短路径。传递环可能推导自关系。默认仅输出新增事实，将 `includeAsserted` 设为真可同时查看相关原始断言。规则列取值为 `asserted`、`inverse`、`symmetric`、`transitive` 或 `chain`。证据为推导所用的原始边 ID，逆向推导时按相反顺序列出。

### 1、从引用和提及推导关联主题

在文章图中，社区公园观察引用城市树木调查，后者提及城市热岛。下面的参数可让 `ontology.infer` 推导前者与城市热岛存在间接关联。可用 `RelatedTopic` 区分这类关联与文中直接提及的主题。

```json
{
  "options": {
    "chains": [{"left":"Cites", "right":"Mentions", "relation":"RelatedTopic"}],
    "explain": true
  }
}
```

- `chains` 中每个对象声明一条二元关系链。存在 `a -left→ b` 和 `b -right→ c` 时可推出 `a -relation→ c`。三个名称都必填。结论可成为其他链、逆关系或传递规则的前提，长链可通过命名中间关系组合。原有断言优先保留。投影的 `edgeLabels` 限制输入边，无法用它隐藏推导结果。
- `explain:true` 在每行末尾追加 `proof` 列。其数组依次给出所用事实和推导步骤，最后一步为本行结论。每项含 `source, relation, target, rule, premises`。断言的 `premises` 为空并额外带有 `edgeId`。其他步骤引用当前数组中从 0 开始计数的前提位置，关系链按左右顺序引用。多步推导共享的前提在同一证明中仅列一次。默认省略该列，保留基础证据。

## 四、验证与定位

在上面的 Alice 示例中执行 `CALL ontology.validate($options) RETURN *`，以下参数应产生一条缺少 email 的报告。

```json
{
  "options": {
    "required": {"Person": ["name", "email"]},
    "disjoint": [["Person", "Organization"]],
    "shapes": [
      {"relation": "INSTANCE_OF", "domain": "Actor", "range": "Concept", "min": 1, "max": 1}
    ]
  }
}
```

验证按当前可见事实进行，节点的类型包含节点表名和 `ontology.types` 推出的类名。沿用 `className`、`instanceOf` 和 `subClassOf`。使用到的类名必须是非空且可唯一识别类节点的文本。规则中的类与关系列名按原样匹配，未出现的类型没有待校验实例。验证不会自动合并 `ontology.infer` 推导出的关系。

| 检查 | 语义 |
|---|---|
| cycle | 无须配置。每个处于子类环中的节点报告一条证据链 |
| required | 指定类型的必需属性，字段缺失或为 NULL 时报告 |
| disjoint | 禁止同一个节点同时具有一对互斥类型 |
| domain、range | 每个形状对该标签的每条显式边检查源、目标类型 |
| cardinality | 对每个 domain 实例按该标签的不同目标节点计数，含类型错误的目标。默认最小 0、最大不限。平行边只算一个目标 |

结果列为 `subject, rule, relation, target, detail`。无违规时返回零行。详情包含违反的条件、边 ID、实际计数或环证据。缺少断言与未声明的规则应分别处理，不能将空结果等同于本体完备。

### 1、节点与关系属性

可将 `properties` 与上面的验证选项合用。在文章图中传入以下参数可检查业务键、题名和证据非空，限制业务键范围，并限定主题集合。

```json
{
  "options": {
    "properties": [
      {"class":"Paper", "property":"id", "datatype":"INT64", "required":true, "minInclusive":1},
      {"class":"Paper", "property":"name", "datatype":"STRING", "required":true, "minLength":1, "maxLength":256},
      {"class":"Topic", "property":"name", "datatype":"STRING", "in":["城市热岛","树冠覆盖","步行舒适度"]},
      {"relation":"Mentions", "property":"evidence", "datatype":"STRING", "required":true, "minLength":1}
    ]
  }
}
```

- 每条规则用 `class` 或 `relation` 二选一指定适用对象。前者包括继承该类型的节点，后者对每条显式边单独检查，保留平行边。`property` 指属性名，不允许以下划线开头。`datatype` 必填，取 `STRING`、`BOOLEAN`、`INT64`、`DOUBLE`。属性未声明或值为空时仅在 `required:true` 下报告。值类型不符时报告 `datatype` 并停止该条规则对该值的其他检查。
- `in` 是同类型非空数组，字符串精确匹配。数字可配置含端点的 `minInclusive` 和 `maxInclusive`。`INT64` 按整数比较，`DOUBLE` 允许使用整数作参数，按双精度比较。字符串长度限制 `minLength` 和 `maxLength` 按 Unicode 标量个数计算。规则内的取值约束同时生效，每个违规分别报告。空值参数、额外字段、类型不匹配的范围及上下界颠倒均使整次请求失败。
- `detail.index` 是原 `properties` 数组从 0 开始计数的位置。`detail` 还含属性名、预期类型、适用类和边 ID。`actual` 给出实际类型、数字或长度，缺失属性和枚举违规时留空。用 `subject` 或 `detail.edgeId` 回查对应记录。

## 五、资源与回归

关系闭包在稠密图上可能产生平方数量的三元组，传递连接代价可达立方量级。解释会为每行结果单独展开证明，在大图上应先缩小投影。全量类型与验证会多次遍历类层级。规则名或配置无效时返回 `bind`。取消或超过预算时返回 `cancelled` 或 `budget`，不交付部分结果。工作单位与内存分配为估算。

集中验证命令为 `cargo test --locked -p pavodb-analytics ontology`。[合成用例](../../crates/pavodb-analytics/src/ontology/tests.rs)覆盖多级继承、环、晚到逆关系、递归关系链及证明、平行边、互斥与基数、属性类型与大整数边界、失效规则及取消。
