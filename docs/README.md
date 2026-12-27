# PavoDB 文档中心

> **维护提示** — 新增主题、实现状态或决策变更时调整导航
> **最后验证** — 2026-12-28

## 一、从任务进入

新加入项目可先看[项目现状](01-overview/01-introduction.md)，再按下表选择入口。正式页记录已落实的行为，规格和实施计划带有独立状态。

| 任务 | 入口 |
|---|---|
| 了解现有项目 | [开发起步](02-getting-started/01-development.md) · [配置](03-config/01-workspace.md) · [模块现状](04-modules/01-overview.md) |
| 使用数据库 | [Rust 批量导入与逻辑计划](10-developer-api/00-overview.md) · [C ABI 与 ctypes](../crates/pavodb-ffi/README.md) · [独立 CLI](11-hosts/00-overview.md) · [HTTP 事务服务](11-hosts/01-http.md) · [Bolt 服务](11-hosts/02-bolt.md) · [内核实测](08-progress/05-engine.md) · [社区案例与复核](08-progress/06-review.md) · [按需读取与访问计划](08-progress/07-storage-and-planning.md) · [磁盘 Cypher 和 M23](08-progress/08-disk-cypher.md) |
| 建立知识库 | [身份与变更](04-modules/08-knowledge-journal.md) · [RDF 和词表](04-modules/09-rdf-skos.md) · [推理](04-modules/10-inference.md) · [形状检查](04-modules/11-validation.md) · [检索与撤权](04-modules/12-knowledge-search.md) |
| 接入应用 | [Agent Skill](../skills/pavodb-integrate/SKILL.md) · [MCP](../tools/mcp/README.md) · [TypeScript](../tools/typescript/README.md) · [RDF](../tools/rdf/README.md) · [Python 客户端](../tools/python/README.md) · [图分析与知识应用](04-modules/01-overview.md) |
| 维护与验证 | [文档规范](00-doc-rules.md) · [变更检查](05-maintenance/01-change-review.md) · [升级、回退与恢复](05-maintenance/02-recovery.md) · [构建](06-build/01-local-checks.md) · [跨系统验证清单](06-build/02-platform-validation.md) · [200 个核心场景](06-build/03-core-acceptance.md) |
| 阅读研究 | [借鉴台账](07-inspired/00-overview.md) · [知识图谱与本体调研](09-archive/specs/2026-12-19-knowledge-engines-design.md) · [K0 至 K8 原始计划](09-archive/plans/2026-12-20-knowledge-roadmap.md) · [规格与实施计划](09-archive/00-overview.md) |
| 文件与会话 | [文件保全、撤权与语义](08-progress/20-storage-and-semantics.md) · [平台与恢复](08-progress/21-preview-validation.md) · [缓存与邻接审计](08-progress/22-cache-and-audit.md) · [开库与整场耗时](08-progress/23-session-comparisons.md) · [连续性记录](08-progress/24-endurance.md) · [慢回执与中断](08-progress/25-write-latency.md) |
| 最新复验 | [导入与检索性能](08-progress/26-import-and-search.md) · [平台、客户端与归档](08-progress/27-package-evidence.md) |
| 集成实测 | [预览与复验](08-progress/19-integrated-preview.md) · [分组核对、参数与分页](08-progress/18-audit-and-pagination.md) |
| 分项实测 | [开库、查询与试导入](08-progress/15-query-and-import.md) · [检索、授权与形状校验](08-progress/16-retrieval-and-validation.md) · [预览包、兼容与恢复](08-progress/17-preview-matrix.md) |
| 查看落地 | [里程碑](08-progress/01-status.md) · [关系导入、开库审计与推理复验](08-progress/14-import-audit-and-inference.md) · [写入一致性与客户端复验](08-progress/13-write-validation.md) · [低内存读写和形状复验](08-progress/12-batch-and-validation.md) · [K0 至 K8 结果](08-progress/09-knowledge-roadmap.md) · [Windows 与 Linux](08-progress/10-platform-evidence.md) · [负载与恢复实测](08-progress/11-workload-results.md) · [M2 应用接入](08-progress/04-m2-integration.md) · [M2 首轮验证](08-progress/03-m2-results.md) · [M1 实测](08-progress/02-m1-results.md) · [开发者接口](10-developer-api/00-overview.md) · [宿主与可视化](11-hosts/00-overview.md) |

## 二、规划与设计的阅读顺序

先看[下一轮优先级](09-archive/plans/2026-12-28-next-priorities.md)和[项目借鉴记录](07-inspired/00-overview.md)。本轮实现见[按需查询](11-hosts/03-disk-session.md)、[可恢复导入](10-developer-api/02-resumable-import.md)、[检索刷新](04-modules/12-knowledge-search.md)、[双客户端](../tools/python/README.md)和[格式与恢复](05-maintenance/02-recovery.md)。本轮的[原始建议与验收条件](09-archive/plans/2026-12-26-verified-workloads.md)沿用[大图交互、导入恢复与检索更新](09-archive/plans/2026-12-21-next-stage.md)，其中列出了优先级、限制和验收条件。

先看[内核设计](09-archive/specs/2026-12-19-engine-design.md)和[兼容规则](09-archive/specs/2026-12-19-compatibility-design.md)，再读[里程碑](09-archive/plans/2026-12-19-roadmap.md)与[职责分工](09-archive/plans/2026-12-19-agent-work-packages.md)。具体任务以实施台账记录的前置条件为准。
