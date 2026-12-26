# Apache Jena

> **维护提示** — 改形状、约束或标准语料时重新核对版本和差异
> **最后验证** — 2026-12-26

## 一、形状与报告

[Apache Jena SHACL 文档](https://jena.apache.org/documentation/shacl/)把形状、被检图和校验报告分开。PavoDB 已有[独立驱动](../../../tools/semantics/README.md)，固定 W3C data-shapes 提交 `41980211ea54266a7d882ecd82844e99ba3d8bc4` 和 Jena 5.5.0。历史复验见[形状样本结果](../../08-progress/12-batch-and-validation.md)。[此前的 Ubuntu 复验](../../08-progress/14-import-audit-and-inference.md)使用 Temurin 21.0.13.1+2，W3C 固定 47 项全部满足预期，三方一致 46 项。知识库 38 项冻结测试与 W3C 和 Jena 对照独立统计。

用[固定与补充清单](../../../tools/semantics/README.md)分别对照焦点节点、路径、值、约束组件和严重度。`uniqueLang-001` 的三个结果只有 Jena 带值字段。`path-sequence-002` 的两个结果仅路径表示有别。PavoDB 在[显式复合路径模式](../../04-modules/11-validation.md)中保留 W3C 预期的三段列表，Jena 返回多一层嵌套的列表。[比较器回归](../../../tools/semantics/test_shacl_reports.py)保留这两类差异。`complex/shacl-shacl` 仍因 `sh:declare` 被拒绝。未把 Jena 引入 PavoDB 内核，也未据此声明完整 SHACL 支持。
