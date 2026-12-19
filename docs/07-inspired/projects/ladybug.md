# Ladybug

> **维护提示** — 语法或导出布局变化时更新
> **最后验证** — 2026-12-19

## 一、固定版本

[0.21.2](https://github.com/LadybugDB/ladybug/tree/v0.21.2) 对应 `c473940c7`。参考[语法](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/antlr4/Cypher.g4)、[邻接分组](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/include/storage/table/csr_node_group.h)和[磁盘版本](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/include/storage/storage_version_info.h)。0.16.1 和 0.21.2 分别对应 40、47。当前只借鉴设计。

## 二、实测限制

0.21.2 的 505 个测试文件提取出 5,213 条单行样本。原版 arm64 macOS 静态库在单端点对示例可整库导出，包含多端点关系表时拒绝，指定整库 CSV 也被拒绝。对单个端点对的查询结果做 COPY 可导出中文属性。详见[该版导出逻辑](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/binder/bind/bind_export_database.cpp)。不能将[当前在线迁移指南](https://docs.ladybugdb.com/migrate/)的能力回填到所有版本。
