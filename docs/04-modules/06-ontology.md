# 本体推理与图约束

> **对应代码** — [入口与类层级](../../crates/pavodb-analytics/src/ontology.rs)、[关系闭包](../../crates/pavodb-analytics/src/ontology/infer.rs)、[约束检查](../../crates/pavodb-analytics/src/ontology/validate.rs)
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

结果列为 `source, relation, target, rule, evidence`。原有三元组先入队，后续规则不断补充新三元组直到没有新增。相同三元组只保留首次证明，忽略平行边及属性差异，证明未必是最短路径。传递环可能推导自关系。默认仅输出新增事实，将 `includeAsserted` 设为真可同时查看相关原始断言。规则列取值为 `asserted`、`inverse`、`symmetric` 或 `transitive`。证据为推导所用的原始边 ID，逆向推导时按相反顺序列出。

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

## 五、资源与回归

关系闭包在稠密图上可能产生平方数量的三元组，传递连接代价可达立方量级，证明也会占用内存。全量类型与验证会多次遍历类层级。规则名或配置无效时返回 `bind`。取消或超过预算时返回 `cancelled` 或 `budget`，不交付部分结果。工作单位与内存分配为估算。

集中验证命令为 `cargo test --locked -p pavodb-analytics ontology`。[合成用例](../../crates/pavodb-analytics/src/ontology/tests.rs)覆盖多级继承、环、晚到逆关系、平行边、互斥与基数、失效规则及取消。
