# 项目现状

> **对应代码** — `Cargo.toml` 定义工作区，`crates/pavodb/src/lib.rs` 为应用入口
> **维护提示** — 内核、技术决策或对外承诺改变时复核
> **最后验证** — 2026-12-20

## 一、项目边界

PavoDB 是以嵌入式 Rust 内核为中心的属性图数据库开发预览。Rust 应用通过会话传入参数和单条 Cypher，读写内存图或实验性磁盘图。支持通过 [C 接口](../../crates/pavodb-ffi/README.md)进程内调用，通过[命令行或 JSONL](../11-hosts/00-overview.md)独立运行，或单独启动[HTTP 数据库服务](../11-hosts/01-http.md)或 [Bolt 直连服务](../11-hosts/02-bolt.md)。[运行示例](../02-getting-started/01-development.md)使用合成数据。

默认构建采用自有查询层、redb 分记录持久化与可裁剪的[只读分析过程](../04-modules/01-overview.md)。Relate 适配器保留为独立对照，两个程序不共享数据库文件。选型依据和仍需验证的条件见[实测记录](../08-progress/03-m2-results.md)。

来源审计、词表和本体校验使用单独构建的[知识账本](../04-modules/08-knowledge-journal.md)。可信应用负责身份和访问控制，普通图服务不提供原始事件流。选型时先看[K0 至 K8 的适用条件](../08-progress/09-knowledge-roadmap.md)。

## 二、兼容承诺

已验证部分语言行为和有限类型的跨库往返。SDK 源码兼容、原文件直读、二进制兼容与 Neo4j 协议分别评估。尚无稳定格式、升级保证或生产发布。长期目标见[验收规格](../09-archive/specs/2026-12-19-compatibility-design.md)。
