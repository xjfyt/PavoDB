# Relate

> **维护提示** — 候选解析器或完整引擎试验结果变化时更新
> **最后验证** — 2026-12-19

## 一、解析入口

[relate-parser 1.7.0](https://docs.rs/crate/relate-parser/1.7.0) 默认解析入口接受 3,951/4,555 条 Kuzu 和 4,428/5,213 条 Ladybug 单行样本。Ladybug 的 33 条 shortest_path 样本均未通过。成功得到语法树后，仍需独立验证变量作用域、类型、执行结果、错误和副作用。

## 二、底座风险

[存储说明](https://github.com/relatedb/relate/blob/main/docs/guides/storage-engine.md)描述内存匹配、日志和快照。说明文件跟随上游主线，完整引擎试验需另锁提交，评估大于内存预算的工作集。[路线 A](../../../prototypes/adapter/README.md) 在 Rust 1.98.1 下使用 Relate 和 relate-parser 1.2.0，按 Apache-2.0 引入独立程序。路线 B 使用自有解析器，以上 1.7.0 探针结果不可移用。
