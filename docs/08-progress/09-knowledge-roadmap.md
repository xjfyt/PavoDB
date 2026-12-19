# 知识图谱与本体实施结果

> **对应代码** — [嵌入式数据库](../../crates/pavodb/src/lib.rs) · [独立服务](../../crates/pavodb-server/src/main.rs) · [本地账本](../../crates/pavodb-knowledge/README.md) · [验收清单](../06-build/03-core-acceptance.md)
> **维护提示** — 修改开关、格式、批准的读写范围或验收条件时，同步本页、模块合同、平台记录和恢复手册
> **最后验证** — 2026-12-20

## 一、适用范围

[原计划](../09-archive/plans/2026-12-20-knowledge-roadmap.md)的 K0 至 K8 均已实现对应切片并执行验证。版本仍为 `0.0.0`。适用系统、已知差异及复验结果见 [Windows 与 Linux 记录](10-platform-evidence.md)。数据规模、实测资源和中断恢复见[负载报告](11-workload-results.md)。适合用合成数据或有授权的离线副本验证下表中的场景。保留原系统和原始数据。正式替换、发布渠道、版本承诺及许可另作决定。

| 目标 | 建议 | 边界 |
|---|---|---|
| 本地属性图 | 可做受限试用 | 常驻查询须容纳整图和快照。大图先用显式磁盘路径，按需点写仅开放受限更新 |
| 词表、来源审计、撤权后检索 | 可在可信本地进程试用 | 使用专用账本和当前授权。重开会重放历史。服务、普通导出工具及 MCP 不提供原始账本访问 |
| 客户端通过 HTTP 或 Bolt 读写 | 仅限回环开发验证 | 选择一种服务模式。HTTP 令牌与 Bolt 用户策略分别配置。无 TLS、跨租户托管、路由、集群或高可用承诺 |
| 直接替换现有图数据库或企业本体平台 | 暂不扩大 | 有未覆盖方言、协议和标准。先逐项核对应用查询、授权、资源、恢复及故障处置 |

## 二、逐项交付

| 批次 | 可用能力与默认值 | 验证入口和限制 |
|---|---|---|
| K0 存储与查询 | [v2 按需读](../../crates/pavodb/DISK_QUERY.md)提供计划、计费、取消和批次输出。主键和双向邻接之外的[属性索引](../../prototypes/storage/INDEX.md)按字段显式建立。量词、列表、可选路径、受限子查询与[时态](../../prototypes/execution/TEMPORAL.md)分开验证，时态需启用 `temporal` | [M23 及原版差分](../../tools/conformance/K0.md) · [分阶段测量](../../tools/bench/workload.md)。普通会话不自动切换到磁盘执行，超出磁盘子集须由应用选择合适路径 |
| K1 身份与模式 | [属性约束、试迁移和回退](../10-developer-api/00-overview.md)覆盖必填、复合唯一、改名、无损转换、主键和端点变更。稳定身份由[映射修订](../04-modules/08-knowledge-journal.md)管理 | 验证类型化源键、注销、重放与两次同参与者事件。试迁移固定源快照，展示失效查询和索引影响。只向新目录发布，业务切换需另行执行 |
| K2 客户端 | 独立进程默认 [HTTP](../11-hosts/01-http.md)，显式选择 [Bolt 5.4](../11-hosts/02-bolt.md)。可关闭分析过程。授权按[可见投影](../10-developer-api/01-projected-reads.md)限制 | 官方 Python 驱动 6.0.3。核对协商、拉取、丢弃、超时、重置、池复用、撤权和断开。没有书签承诺。图对象按 PavoDB 结构返回 |
| K3 证据与历史 | 选用 `pavodb-knowledge`，独立 v2 文件，格式 1。保存来源修订、片段、限定条件、半开有效区间和获知时间，时间为 UTC 微秒 | [S01–S11](../../tools/semantics/knowledge-v1.json) 验证身份和来源变更、预算、备份与重放。新来源默认私有，撤权对历史查询也生效 |
| K4 图交换与词表 | [离线导入](../04-modules/09-rdf-skos.md)支持 N-Triples、N-Quads、Turtle。保留图名、语言和词项，按文档及修订隔离空白节点。SKOS 可查双语标签、层级和映射 | S12–S16 与 [RDF 独立校验](../../tools/semantics/README.md)。含命名图使用 N-Quads。先审查来源、重数和限定条件的损失报告，再接受投影。恢复原件需保留账本 |
| K5 形状与提交 | [SHACL 子集](../04-modules/11-validation.md)使用独立形状和数据。提交默认不做形状拦截，可选 `report` 或 `enforce`，显式选择图与规则 | S17–S25 核对变化影响、删除关系、规则切换与回滚。无法界定影响范围时全检或报错。报告模式允许保存违规数据，不能只看进程退出码 |
| K6 规则与证明 | [版本 1 规则](../04-modules/10-inference.md)覆盖子类、子属性、定义域、值域、互逆和 SKOS 上位。显式选择规则集，按可见证据和图分别推导 | S26–S31 核对多证明、循环、撤回、权限和资源耗尽。过期证明不能继续使用。尚无完整 OWL 或跨图全局闭包 |
| K7 游标与检索 | [变更消费与索引](../04-modules/12-knowledge-search.md)校验流名、提交位置和摘要。按身份、双时间与规则构建 BM25、HNSW、证明与社区结果 | S32–S36 核对重复投递、断档、丢失外部游标、落后拒绝、备份追平与再建。嵌入由调用者提供，跨库必须向可信源核实最新位置 |
| K8 稳定性 | [200 个核心场景及 38 个语义场景](../06-build/03-core-acceptance.md)分别冻结。提供[平台检查](../06-build/02-platform-validation.md)与[回退演练](../05-maintenance/02-recovery.md) | 每个平台、特性组合、上游实现与大图负载分别判定。外部标准差异、未跑项目和硬限额失败保留原始分母 |

## 三、两个贯穿场景

**供应商资格**以两份证明支持同一结论。重复导入不增加来源。三月登记、二月生效的更正改变当前视图，仍可按二月当时所知追溯。撤回最后一份有效证据后，循环不能独立维持结论。旧索引必须拒绝，恢复后逐时点核对来源、可见性与查询结果。

**双语术语库**让两份词表使用相同的空白节点名称，又让同一简称指代不同概念。修订首选名并删除一条上位路径后，保留另一条证明和可追溯的旧键。核对按语言检索、图同构以及平行陈述投影损失。

[事件投影](../../crates/pavodb-knowledge/tests/event_projection.rs)在应用层按稳定事件 IRI 配对角色，再从账本补入区间和来源，核对五个时点的平行边。[供应商检索](../../crates/pavodb-knowledge/tests/supplier_recovery.rs)按十种时间和身份组合比较恢复前后词法、向量和证明结果。两项独立于冻结分母。

在仓库根目录先运行两个场景所属的完整语义清单。报告需使用新文件名。跨机交换另用[封闭副本演练](../../tools/semantics/portable_book.py)。

```bash
cargo build --locked --release -p pavodb -p pavodb-knowledge
python tools/semantics/run_knowledge.py --release --report knowledge.json
cargo test --release --locked -p pavodb-knowledge --test event_projection --test supplier_recovery
python tools/bench/recovery_drill.py --bin-dir target/release --report recovery.json
```

## 四、停止条件

出现已确认数据丢失、越权、撤回后当前检索仍返回证据、错误结果被当作成功、未披露的不可逆变更或取消后写者长期不释放时，停止扩大试用。封存合成复现、文件摘要和操作顺序，按[恢复手册](../05-maintenance/02-recovery.md)验明状态，再复跑原始失败场景及独立清单。未验证的系统、驱动、负载或格式不得借用其他组合的结论。
