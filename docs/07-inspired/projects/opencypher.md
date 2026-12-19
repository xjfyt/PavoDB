# openCypher

> **维护提示** — 语料版本、分母或跳过规则变化时更新
> **最后验证** — 2026-12-20

## 一、固定测试集

使用 [TCK](https://opencypher.org/resources/) 的 [M23 快照](https://github.com/opencypher/openCypher/tree/007895aff5f33097d67b2e48a0a2babd6bd18590)。Helix 的加载器展开 3,897 个场景。忽略预期报错或非单主体查询的 695 个场景后，得到 3,202 条正向主体。

## 二、证据解释

Relate 解析接受 3,202 条，Helix 解析接受 1,839 条，后者绑定后有 1,187 条。没有执行 Given、参数、断言和副作用检查。PavoDB 的[独立适配器](../../../tools/conformance/TCK.md)保留全部 3897 个场景位置，对能完整解释的步骤实际执行。跳过项和执行失败分开记录。Helix 的 3202 条主体与此适配器的可执行子集不可直接比较。
