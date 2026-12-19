# Kuzu

> **维护提示** — 基线或迁移读法变化时更新
> **最后验证** — 2026-12-19

## 一、冻结参照

[Kuzu 0.11.1](https://github.com/kuzudb/kuzu/tree/v0.11.1) 对照提交 `13ca63816`。[存储头](https://github.com/kuzudb/kuzu/blob/v0.11.1/src/include/storage/storage_version_info.h)标明 KUZU 与版本 39。该版的 457 个测试文件提取出 4,555 条单行样本。M1 已用 0.11.1 Python 包及同版原生库执行[原版对照](../../08-progress/02-m1-results.md)。

## 二、可借鉴部分

把 DDL、强类型、目录内省、参数化查询与 C 客户端示例作为历史兼容输入。读取器要分别标明原生库版本、语言包版本和文件版本，不按扩展名推断。当前仅作对照。
