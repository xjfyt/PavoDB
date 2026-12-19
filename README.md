# PavoDB

> **维护提示** — 项目阶段、可运行入口或支持范围变化时更新
> **最后验证** — 2026-12-19

**An embedded graph database project in Rust.** PavoDB aims to run Cypher inside an application, support migration from Kuzu and Ladybug, and offer optional visualization through AtlasGraph.

**当前处于设计阶段。** 仓库已有可构建的 Rust 工作区与实施计划。尚无可查询的数据库、安装包、容器或稳定 API。`0.0.0` 是工作区占位版本。

[架构设计](docs/09-archive/specs/2026-12-19-engine-design.md) · [实施计划](docs/09-archive/plans/2026-12-19-roadmap.md) · [十个工作包](docs/09-archive/plans/2026-12-19-agent-work-packages.md) · [进度](docs/08-progress/01-status.md) · [文档中心](docs/README.md)

## 一、目标

希望开发者在进程内打开本地图，通过参数化 Cypher 查询路径，按需启动服务，并用 [AtlasGraph](https://github.com/xjfyt/AtlasGraph) 浏览同一份数据。

| 方向 | 第一批要证明的能力 |
|---|---|
| 嵌入式 | 无服务启动、同步事务、有界遍历、关闭后可恢复 |
| Cypher | 建表、属性与关系、空值、变量作用域、路径重数和错误语义 |
| 数据迁移 | 从固定版本的 Kuzu / Ladybug 读取逻辑数据，校验多端点关系、平行边与类型 |
| 可视化 | 独立桌面工具与可选 Web 只读浏览，默认库不依赖 UI |
| 知识图谱 | 在基础图可用后加入证据、时态、混合检索和图算法 |

## 二、检查当前工作区

准备 Rust 1.98.1 与 Python 3.9+，在仓库根目录运行以下命令。当前验证覆盖工程结构与文档导航。

```bash
cargo check --locked --workspace
python3 scripts/check-docs.py
```

开发前阅读[协作说明](AGENTS.md)、[本地检查](docs/06-build/01-local-checks.md)和[兼容验收设计](docs/09-archive/specs/2026-12-19-compatibility-design.md)。
