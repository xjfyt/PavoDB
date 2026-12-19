# RDF 交换与 SKOS 词表

> **对应代码** — [RDF](../../crates/pavodb-knowledge/src/rdf.rs) · [词表](../../crates/pavodb-knowledge/src/skos.rs) · [用例](../../crates/pavodb-knowledge/tests/rdf.rs)
> **维护提示** — 词项、空白节点作用域、集合投影和标签匹配变化时重放固定语料
> **最后验证** — 2026-12-20

## 一、离线导入

启用[知识账本](08-knowledge-journal.md)后，用 `Document::parse_rdf(format, input, base, budget)` 读取单份 UTF-8 文档。格式为 N-Triples、N-Quads、Turtle，对应 `nt`、`nq`、`ttl`。只有 Turtle 可选外部基准 IRI。解析不访问网络，单份限制 4 MiB 和 5 万个不同四元组。实际提交仍须满足批次字节预算。解析遇错整份拒绝。

每个词项使用规范化的 RDF 1.1 写法。保留词法形式、语言、数据类型和图名，默认图的名称为空。相同四元组在单份导入中按集合去重，断言编号和定位按排序后的四元组位置生成。需要原始页码、平行陈述或置信度时，由导入方提供带独立编号、定位和限定条件的 `Assertion`。不要用排序位置跨修订追踪业务身份。

同一解析内的空白节点共享编号。读取 `Evidence::scoped_fact()` 时，空白节点按数据集、源、文档和修订隔离，图名也遵守此规则。不同文档同名空白节点不相连。不同修订间需要保持身份时请使用 IRI。

## 二、导出与恢复

`Knowledge::rdf_export` 在当前授权和双时间视图下生成集合，先检查 `report()` 的可见来源、陈述数、不同四元组、折叠的平行陈述、命名图、带时间或限定条件的陈述及文本或向量文档数。来源修订、定位、授权和事件历史不会编码在 RDF 中。可见来源非空时，调用者须明确接受这种投影，才能运行 `render`。含命名图只能输出 N-Quads。Turtle 输出采用其 N-Triples 子集，不保留注释、前缀和文档顺序。要恢复原始证据及其重数，使用账本副本与变更流。

## 三、词表

`Knowledge::vocabulary` 按单个图读取概念、概念方案、`inScheme`、首选及替代标签、直接上下位、显式传递上下位和双向 `closeMatch`。不自动合并概念。通过 `lookup` 精确匹配词面，语言标签忽略 ASCII 大小写，无语言文本使用空语言串。同名词返回所有匹配概念，同语言多个首选词保存在 `conflicts`。

`broader` 只保留直接上位。`ancestors` 在预算内沿非空路径去重，可以经环路返回起点。两次词表修订分别提交，指定记录时间可回查旧标签和旧路径。运行 `cargo test --locked -p pavodb-knowledge --test rdf` 复核。
