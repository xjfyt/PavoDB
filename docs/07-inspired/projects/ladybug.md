# Ladybug

> **维护提示** — 复核参考版行为、社区提案及本仓回归时更新
> **最后验证** — 2026-12-19

## 一、固定版本

[0.21.2](https://github.com/LadybugDB/ladybug/tree/v0.21.2) 对应 `c473940c7`。参考[语法](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/antlr4/Cypher.g4)、[邻接分组](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/include/storage/table/csr_node_group.h)和[磁盘版本](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/include/storage/storage_version_info.h)。0.16.1 和 0.21.2 分别对应 40、47。当前只借鉴设计。

## 二、实测限制

0.21.2 的 505 个测试文件提取出 5,213 条单行样本。原版 arm64 macOS 静态库在单端点对示例可整库导出，包含多端点关系表时拒绝，指定整库 CSV 也被拒绝。对单个端点对的查询结果做 COPY 可导出中文属性。详见[该版导出逻辑](https://github.com/LadybugDB/ladybug/blob/v0.21.2/src/binder/bind/bind_export_database.cpp)。不能将[当前在线迁移指南](https://docs.ladybugdb.com/migrate/)的能力回填到所有版本。

## 三、嵌入时的共存边界

[问题 #392](https://github.com/LadybugDB/ladybug/issues/392) 报告同一 Rust 程序静态链接 `lbug 0.15.3` 与 `kuzu 0.11.3` 时，冲突来自两套原生依赖公开的 CRoaring、Parquet 等符号。[维护者答复](https://github.com/LadybugDB/ladybug/issues/392#issuecomment-4269077582)表示不计划修复。另见 [Windows 静态库 #1963](https://github.com/LadybugDB/ladybug/issues/1963)。这些记录不证明任何其他版本已解决冲突。

PavoDB 的 Rust 内核不依赖这两套引擎。C 动态库导出以 `pavodb_v1_` 开头，与[公开头文件](../../../crates/pavodb-ffi/include/pavodb.h)逐项核对。macOS 还检查安装名可重定位。具体结果见[复核记录](../../08-progress/06-review.md)。

迁移程序或图浏览器需要同时使用三个引擎时，建议给两个参考引擎分配独立进程，各自持有连接并通过值交换数据。[差分工具](../../../tools/conformance/reference.py)即按单引擎进程工作。固定版 Python 扩展在同一进程中会重复注册 `Database`。这个加载期冲突独立于 #392 的链接期冲突。没有验证原始两套静态库共同链接。

## 四、社区案例与本仓处理

以下按问题机制选取公开案例。PR 提案与固定版本的可用能力分开记录。仅参照公开行为自行实现和验证，未引入上游引擎代码。

| 议题与来源 | PavoDB 处理与证据 |
|---|---|
| [#1848](https://github.com/LadybugDB/ladybug/issues/1848) 与 [PR #1851](https://github.com/LadybugDB/ladybug/pull/1851)、[PR #1853](https://github.com/LadybugDB/ladybug/pull/1853) 的 MERGE 映射赋值 | 原基线解析失败。现支持分支字面量和 `+=` 对象参数，保留省略列。[测试](../../../crates/pavodb/tests/patches.rs)覆盖交换字段、主键保护与动态行回滚。 |
| [#1958](https://github.com/LadybugDB/ladybug/issues/1958)、[#1961](https://github.com/LadybugDB/ladybug/issues/1961) 与 [PR #1962](https://github.com/LadybugDB/ladybug/pull/1962) 的实体来源 | 原基线把聚合后展开的节点当作动态值。现保留可确认的一层实体类型。[作用域用例](../../../crates/pavodb/tests/entity_scope.rs)同时核对命名路径、分支隔离及伪造映射。 |
| [#1966](https://github.com/LadybugDB/ladybug/issues/1966)、[#1970](https://github.com/LadybugDB/ladybug/issues/1970)、[PR #1968](https://github.com/LadybugDB/ladybug/pull/1968) 与 [PR #1969](https://github.com/LadybugDB/ladybug/pull/1969) | 限制可选匹配的标签推断范围。补测双起点、零匹配、平行边、已有节点独立成段及路径名重用。部分场景原本已正确。 |
| [#1971](https://github.com/LadybugDB/ladybug/issues/1971)、[PR #1815](https://github.com/LadybugDB/ladybug/pull/1815)、[PR #1902](https://github.com/LadybugDB/ladybug/pull/1902) 与 [PR #1906](https://github.com/LadybugDB/ladybug/pull/1906) | [节点扫描](../../../crates/pavodb/tests/scans.rs)先按排序键筛页，按投影别名优先级取值。对照通用路径核验同键、空值与跳行。未实现上游的分组执行模型。 |
| [#1890](https://github.com/LadybugDB/ladybug/issues/1890) 的长路径开销 | [变长遍历](../../../prototypes/execution/tests/traversal_perf.rs)改为前驱索引，限制路径重建与重复检查的开销。分支数仍可随深度急剧增长。 |
| [#1935](https://github.com/LadybugDB/ladybug/issues/1935) 与 [PR #1936](https://github.com/LadybugDB/ladybug/pull/1936) 的失败后资源滞留 | 本仓只缓存语法树。复核发现另一处资源滞留，已修复[失败事务占用写者](../../../crates/pavodb/tests/sessions.rs)，并收紧分页游标与大请求缓冲区的生命周期。 |
