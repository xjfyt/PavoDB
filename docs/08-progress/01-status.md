# 实施台账

> **维护提示** — 阶段启动、决定、测试结果或阻塞变化时更新
> **最后验证** — 2026-12-26

## 一、当前状态

PavoDB 为 `0.1.0-preview.1` 开发预览。[知识图谱与本体 K0 至 K8](09-knowledge-roadmap.md)已按独立切片实现，普通属性图、可信本地知识账本和回环服务分别评审。

最新[关系导入、开库审计与推理复验](14-import-audit-and-inference.md)对应程序提交 `4265d18`。千万边长尾图在 128 MiB 进程限制下完成 1,407 项操作。Windows 交替对照的开库中位时间下降 38.19%，Ubuntu 两轮分别下降 34.02% 和 26.98%。十万和百万边另验均匀、长尾两种分布。1,280 家供应商从超出默认推理步数到完成撤权和恢复对照，Recall@10 为 97.85%。严格缺参策略保持不变。本轮另有 Linux glibc 2.28 用户空间的独立构建。三套环境各通过核心 200 项、知识 38 项与 30 分钟小图恢复短测，单次 24 小时待验。所列验证均为合成或固定样本，完整平台、语义差异和计量条件见复验页。

上一轮 [Windows 与 Ubuntu 写入及客户端复验](13-write-validation.md)的最终归档对应 `59b4f83`，两端核心各 200/200、语义扩展各 38/38，Python 各 31/31、TypeScript 各 17/17。原生程序与 `b6fd9cf` 实测版本摘要一致，128 MiB 限额下的千万边按需会话各完成 1407/1407 个请求。普通图与知识账本完成双向副本往返，Ubuntu 另通过空间不足和虚拟机中断恢复。Rocky 8 用户空间的结论仅适用于[前一轮三端验证](10-platform-evidence.md)的候选。不据此宣布全量方言兼容、稳定格式、授权发布或企业服务可替换。

| 阶段 | 当前结论 | 证据与待核对范围 |
|---|---|---|
| M0 工程起点 | 已完成 | 初始工作区和文档基线 `bbe19e6` |
| M1 路线验证 | 采用自有查询与 redb 主线 | [路线对照](02-m1-results.md)。Relate 独立保留。两个固定原版严格模式各 39/40，显式缺参兼容模式各 40/40 |
| M2 开发预览 | 已有可运行内核和应用接口 | [首批功能](03-m2-results.md) · [应用接入](04-m2-integration.md) · [数据库内核](05-engine.md) · [社区问题](06-review.md) · [按需读取与计划](07-storage-and-planning.md) · [磁盘查询](08-disk-cypher.md) |
| M3 受限试用 | 离线副本可验证，服务限本机开发 | [核心与语义清单](../06-build/03-core-acceptance.md) · [Bolt 合同](../11-hosts/02-bolt.md)。按真实应用查询及权限另验，尚缺本轮 macOS 和完整消费端验证 |
| M4 稳定化 | 已执行本轮兼容和恢复评审 | [升级回退](../05-maintenance/02-recovery.md) · [跨系统检查](../06-build/02-platform-validation.md)。长期运行、最低 Windows 版本、稳定版本策略和许可尚待决定 |

## 二、下一步决策

[新一轮建议](../09-archive/plans/2026-12-26-verified-workloads.md)先区分开库、执行和客户端等待，再按实际工作集决定有界导入和检索更新方向。以下沿用 [P1 至 P5](../09-archive/plans/2026-12-21-next-stage.md) 的顺序列出已有入口。本地试用请保留可重放输入和原件。未验证真实设备掉电和外部消费者部署。

| 任务 | 能力与约束 |
|---|---|
| P1 | [常驻按需会话](../11-hosts/03-disk-session.md)复用审计和快照，写入限同宽整数 |
| P2 | [提交内收据](../10-developer-api/02-resumable-import.md)支持预览、幂等重放和位置查询，普通图导入仍需常驻 |
| P3 | [可见范围索引](../04-modules/12-knowledge-search.md)按可信游标分阶段刷新，撤权或提交状态不明时拒绝旧视图 |
| P4 | [Python](../../tools/python/README.md)、[TypeScript](../../tools/typescript/README.md)分页对照和本地 HTML 只读快照 |
| P5 | [格式回归](../../prototypes/storage/COMPATIBILITY.md)、[连续恢复演练](../05-maintenance/02-recovery.md)以及[打包验证](../06-build/01-local-checks.md) |

1. 根据真实工作集约束选择磁盘读取与有限点写。[千万边样本](11-workload-results.md)在 2 GiB 进程限制下无法常驻读写。两端分别通过 512 MiB 有界读取和 128 MiB 受限点写。评估重开与索引审计成本，保留原失败记录。
2. 按[同口径语料](../../tools/conformance/K0.md)继续扩展可执行断言，优先处理静默错误。明确类型规则、资源限制、未适配夹具和协议缺口，单独跟踪 [SHACL 范围](../04-modules/11-validation.md)与参考实现差异。
3. 按[平台矩阵](../06-build/02-platform-validation.md)补齐未测系统及设备级掉电。用有授权的应用副本重新测量回退窗口，逐项完成[主计划](../09-archive/plans/2026-12-19-roadmap.md)中独立于 K 系列的工作。
