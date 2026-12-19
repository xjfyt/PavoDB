# 模块总览

> **对应代码** — `crates/pavodb/src/lib.rs` 与 `scripts/check-docs.py`
> **维护提示** — 增删模块或出现实际依赖边时同步更新
> **最后验证** — 2026-12-19

## 一、当前模块

`pavodb` 是工作区唯一成员，入口只包含 crate 说明，未导出数据库类型。`scripts/check-docs.py` 是开发工具，运行不依赖 Cargo。

## 二、模块落地规则

在[设计草案](../09-archive/specs/2026-12-19-engine-design.md)列出的模块具备真实实现和测试后，按职责登记入口、上游依赖、错误、资源所有权与验证方式。避免为计划中的每个概念预建一个空 crate。
