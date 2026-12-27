# 变更消费和可见范围检索

> **对应代码** — [检索快照](../../crates/pavodb-knowledge/src/retrieval.rs) · [可恢复文件](../../crates/pavodb-knowledge/src/retrieval/saved.rs) · [回归](../../crates/pavodb-knowledge/tests/retrieval.rs)
> **维护提示** — 修改身份、时间、过滤、嵌入维度或规则后重验召回、权限、检查点和重建
> **最后验证** — 2026-12-27

## 一、从主库取得当前版本

从可信的[知识账本](08-knowledge-journal.md)取得 `head`。每个已经提交的有效批次对应一个严格递增的序号，同时携带流名和前缀摘要。变更流只覆盖专属知识账本。不要将普通图文件的直接编辑作为知识变更通知。

副本的持久位置就是最后成功提交的游标。用 `replica.catch_up(&source, limit, budget)` 每次消费最多 1 至 4096 项，各事件逐个原子提交。中断后重开并从实际位置续读。若调用方需要核实副本足够新，在返回数据前用从权威来源刚取得的游标调用 `require_head`。副本不能自己发现其他机器的更新。摘要不一致、序号断档或其他流会被拒绝，不能跳过缺失区间。外部游标丢失时重开副本读头。连副本也丢失或已分叉时，在新路径恢复一致备份，再追平，或从同名空流重放全部事件。

## 二、构建与查询

`Knowledge::build_index` 为**一个身份、一对时点、一组规则**构建内存快照。先按当前权限选出源修订，再按有效时点投影文本和嵌入。若文档中部分陈述已失效，整份自由文本和文档向量均不用于召回，只索引当前有效的四元组。纯文本或纯向量文档仍按整份修订和授权处理。嵌入由调用方提供，要求相同模型、1 至 4096 维、有限、同维且非零。

构建可见投影时，普通四元组直接借用原始词项，把 N-Quads 行追加到检索正文。主语、宾语或图名为空白节点时，仍按来源和修订限定其作用域。保留换行、转义、语言标签、图名和原来的逐条预算。独立重建的精确检索与刷新使用同一条路径。可用[投影字节对照](../../crates/pavodb-knowledge/src/retrieval/tests.rs)检查实际正文。

| 入口 | 结果和限制 |
|---|---|
| `coverage` | 格式 1 的流名、序号、摘要、身份、双时间、规则、文档数量、向量维度与词法、向量、推理、社区各自的覆盖序号 |
| `search` | [BM25 和 HNSW](07-indexed-search.md) 或混合排序。结果含来源、修订、分数和可用的单路得分 |
| `search_exact` | 同一快照内扫描。也可用 `Knowledge::search_exact` 在当前源视图重新构造投影，无须先建索引 |
| `inference` | 当前范围的[证明与原始证据](10-inference.md) |
| `communities` | 同一范围的原始和推导四元组按图分开，资源之间的关系按事实构边，字面量不构边。用 [Louvain](04-communities.md) 分组，返回词项成员 |

[社区投影](../../crates/pavodb-knowledge/src/retrieval/communities.rs)对每个图单独收集词项。按字符串顺序给资源分配临时编号，带字面量的事实仍保留主语，不把字面量加入成员。不同谓词形成的平行边和自环全部保留。将编号和边直接传给[同一套 Louvain 算法](04-communities.md)，无需先把四元组写入临时图。仍按原有的逻辑节点、边、算法投影和结果计费。超过预算或未收敛时不发布部分结果。

每次查询都要带当前库、调用身份、时点和规则。提交、修改权限、切换时点或规则后，旧快照返回 `stale`，包括对旧事件时点的历史访问。调用者可明确选择当前精确查询，或 `refresh` 重建检索与社区并[按图更新证明](10-inference.md)。`refresh_with_report` 还会返回证明复用和重算的图数。重建失败不改旧对象，过期对象仍不可读。当前版本同步构建，以原子替换的方式发布，不承诺异步追平时间。

## 三、文件和恢复

`save_new` 仅在全新私有目录写入 `search.index`，最后写 `coverage.json`。这两个文件含来源信息或向量和明文内容，与原库一样限制访问。历史版本不自动销毁，撤权后须按应用保留策略处理。只从可信目录调用 `open_index`，重新检查版本、当前可见输入与索引结构，并从原始账本重算证明和社区。缺件、失配或超限时从当前源重新建到新目录。该目录不能替代账本备份。不得直接向不可信请求暴露文件系统、复制和管理接口。

[命令入口](../../crates/pavodb-knowledge/README.md)接受相同字段。复验使用 `cargo test --locked -p pavodb-knowledge --test retrieval`。测试包括旧授权、空库、撤回、时间失效、异维输入、半写文件、重开和副本追平。

## 四、恢复与合成负载复验

`cargo test --locked -p pavodb-knowledge --test replica_crash` 在独立进程完成第二次提交、尚未向调用方回执时强制结束它。重开后验证持久游标，拒绝旧缓存，重复投递，再追平到第三次提交。该测试模拟进程退出。文件系统掉电试验另见[换机清单](../06-build/02-platform-validation.md)。

以下命令在临时目录生成合成账本。报告需使用新路径，Windows 路径补 `.exe`。限额值以 MiB 为单位，Windows 计进程提交量，Linux 计虚拟地址空间。

```bash
cargo build --locked --release -p pavodb-knowledge --example knowledge_search
python tools/bench/limit_worker.py 1024 knowledge --worker target/release/examples/knowledge_search --report search.json
```

[驱动](../../tools/bench/knowledge.py)记录当前源码提交、工作进程摘要、峰值驻留内存和进程读写量。使用同一提交构建[工作进程](../../crates/pavodb-knowledge/examples/knowledge_search.rs)。默认生成 1,024 份 16 维文档，每八份隐藏一份。在同一视图上对交替顺序的精确余弦扫描和 HNSW 进行 5 次预热，再对 1,000 条合成查询各取 10 项，`ef=64`。召回分母为 10,000，命中按来源与修订去重，还要求同一命中的分数完全一致。失败和样本缺失使本次运行失败。时延包括视图核验和排序，排除生成查询向量的时间。保留每次时延、每次命中数和最近秩分位值。

撤回一份、撤权一份后测旧查询被拒绝、精确查询及刷新，过期窗口从提交返回至同步刷新结束。再从一致备份追平并重建。用四份相同关闭副本，分别只打开、追加、追加、只打开，均以可写模式打开并在关闭后重新校验。将两次追加的平均进程写字节减去两次对照的平均写字节，再除以同一更新批次序列化长度。该比值衡量单个合成批次的逻辑 I/O，不能外推成设备物理写放大。文件增量、索引文件字节和进程写入量分别记录。

## 五、按游标分步刷新

[RefreshIndex](../../crates/pavodb-knowledge/src/retrieval/refresh.rs) 供可信 Rust 应用持有一个作用域的内存缓存。每次提供当前权威账本，应用必须确保该句柄来自最新可信来源。缓存核对从创建以来观察到的游标前缀，无法发现从未向其提供的新提交。重启时重新取得权威账本，副本从自己的持久游标继续。

```rust
let scope = SearchScope { view, rules: RuleSet::rdfs(), model: "supplier/v1".into() };
let mut cache = RefreshIndex::new(&source, scope.clone())?;
loop {
    let status = cache.advance(&source, Some(&mut replica), 64, &Budget::default())?;
    if status.ready {
        break;
    }
}
let hits = cache.search(&source, &scope, &request, &Budget::default())?;
```

1. 无副本时把第二个参数换成 `None`。每次 `advance` 重放 1 至 4096 个提交中的一页，或执行投影、检索索引、推理、社区与发布四步之一。最后一步成功才会发布。每步用独立的工作和物化预算，单步包含该阶段全量工作，预算不足需增大再试。可以传入同一预算限制累计工作。取消或超限保留已成功的步骤，重放仅保留已提交的前缀。此接口不设置后台线程、整体内存硬限或完成时限。
2. 通过 `status(Some(&source), Some(&replica))` 读取下一步、权威和副本位置、相差提交数、投影文档数及已发布覆盖。缺少权威来源时状态为 `unknown`，不能据此对外返回结果。若提供了副本，仍会检查副本健康状态，错误会向调用方返回。状态含内部元数据，仅管理员可见。查询总是核对权威来源，未要求副本时可直接从权威来源构建和服务。
3. 观察到新提交时即淘汰旧缓存和半成品。投影、推理、社区和检索共用同一检查点。重建前的查询返回 `stale`，逆序、异流、分叉或副本游标不属于主库前缀返回 `gap`。撤权对历史时点同样有效。查询要求完全匹配的身份、有效时间、获知时间、规则和模型标识。即便向量同维也不复用其他模型的缓存。模型标识由应用按流和实际嵌入模型版本提供，账本没有模型字段，不能自动核实向量的生成方式。改换模型时应先完成整批向量迁移，再为新标识创建缓存。

运行 `cargo test --locked -p pavodb-knowledge --test refresh_index` 复查[状态和拒绝路径](../../crates/pavodb-knowledge/tests/refresh_index.rs)。

在同一已发布缓存上用 `cache.search_exact(&source, &scope, &request, &budget)` 复用可见投影做精确扫描。它和 `cache.search` 一样先核对权威游标及完整作用域。未发布、撤权、退回旧游标或模型不同均拒绝。请求不得指定 `ef`。若要绕过尚未追平的缓存，可用 `source.search_exact` 在当前授权下独立重建投影。

`status`、`advance` 和 `advance_with_timing` 先确认权威游标，再检查副本。只要新提交通过前缀核验，即使副本因提交结果不明而报 `storage`，也已淘汰旧缓存和半成品。随后传入旧来源会得到 `gap`。用当前权威来源完成重建之前，检索、推理与社区读取均返回 `stale`。见[空间不足演练](../10-developer-api/02-resumable-import.md)和[多笔撤权回归](../../crates/pavodb-knowledge/tests/refresh_index.rs)。

`advance_with_timing` 与 `advance` 入参相同。成功后返回下一步的 `RefreshStatus` 和本次已执行的 `RefreshTiming`。后者的 `phase` 是刚完成的工作，`elapsed` 包括游标和状态核对。仅 `Search` 带有[索引内部计时](07-indexed-search.md)，仅 `Communities` 带有社区计算和发布的计时。检查失败时沿用原有重试规则，不返回部分计时，也不提前发布。

## 六、供应商访问调整与恢复测量

[工作进程](../../crates/pavodb-knowledge/examples/refresh_index.rs)默认给 128 家合成供应商各建一份证明、全文和 16 维向量，也可指定 1,280 家，每 8 份中有 1 份对访客隐藏。固定获知时间和有效时间为首批录入时刻。对同一证明交替撤权和授权 25 次，最后一次撤权。每轮核对旧请求被拒、文本、推理和社区的可见性，并把 8 次近邻查询与同一身份的当前账本精确扫描对照。要求结果去重、匹配来源与修订、交集余弦分数一致且没有越权来源。Recall@10 分母为 2,000。生成器从种子 42 开始，先生成文档向量，再继续生成每轮 8 个查询向量，搜索宽度 `ef=64`。同档复跑使用相同查询序列，两个档位的查询向量不同。

```bash
cargo build --locked --release -p pavodb-knowledge --example refresh_index
python tools/bench/refresh_index.py --worker target/release/examples/refresh_index --report refresh.json
python tools/bench/refresh_index.py --worker target/release/examples/refresh_index --suppliers 1280 --report refresh-large.json
```

规模参数只接受 `128` 或 `1280`，两档均用默认预算。初始可见 112 或 1,120 份，最后一次撤权后分别为 111 或 1,119 份。工作进程的 v2 测量记录含首批及 25 次权限调整的写入回执，恢复位置应依次为 `1, 5, 9, 13, 17, 21, 25, 26`。恢复计时结束后重放最后一个事件，要求游标不变且未再次写入。统计驱动按实际交集重新汇总 200 次查询，拒绝缺失报告或规模错配。旧 v1 测量记录只能用于 128 家样本，不提供逐次回执证据。

Windows 加上 `.exe` 后缀。报告使用新路径。无 Git 元数据的源码包须另传 `--revision` 和完整提交号。[统计驱动](../../tools/bench/refresh_index.py)要求 Windows 或 Linux 的进程 I/O 计数。落后窗口从权威提交返回到副本追平及缓存发布，包含一次旧查询拒绝，取 25 次中第 24 小值作为 p95。恢复用时从重开源和首批备份开始，含每页 4 次提交的追平、重建和最终撤权验证。三份账本的关闭后文件长度、进程写入量分别记录。进程写入量包括标准输出等开销，不能等同于物理设备写入或仅归因于索引。缓存仅驻内存。此次合成样本不代表其他数据分布或并发更新。

### 1、两档共享查询与分段计时

另加 `--profile` 生成 v3 测量。用相同的独立种子 `20261226` 顺序生成 200 个 16 维查询向量，两种规模均独立于文档向量的随机序列。工作进程记录按查询和维度顺序连接的小端二进制 `f64` 的 SHA-256，驱动重新生成查询序列核对。旧命令继续生成 v2，两个版本的查询、校验和计时开销不同，应分开比较。

```bash
python tools/bench/refresh_index.py --worker target/release/examples/refresh_index --profile --report shared-128.json
python tools/bench/refresh_index.py --worker target/release/examples/refresh_index --suppliers 1280 --profile --report shared-1280.json
```

1. 每次授权变更后，先验证旧索引查询、精确查询、推理和社区访问都被拒绝，再追平与发布。将发布的证明和当前源独立推理逐项对照。分别记录提交、拒绝旧视图、重放、投影、搜索索引、推理及完成阶段。提交不计入落后窗口。索引子项包含在 `searchNs`，社区和发布包含在 `finishNs`，不要与上层重复求和。
2. 每条查询先从当前权威账本重建可见投影并精确查找。随后轮换 `ef=16/64/256` 近邻查找和复用缓存投影的精确扫描，每个位置每轮占两次。每档单独对照 2,000 个预定位置。工作进程核对身份、修订与交集分数。驱动再从两个种子和授权日程独立生成可见集合与余弦排序，核对精确名单、近邻结果顺序、去重和每档交集。全覆盖搜索必须与精确顺序相同。
3. 四次查询计时结束后，用独立的默认预算各复跑一次，要求完整结果相同。记录每次消耗的工作步数与物化预算字节。两项均按实际预算扣减计算，后者不能用来推算常驻内存。复跑计入进程总用时，单次查询计时不包含复跑。
4. v3 要求每轮落后窗口和窗口内已计阶段合计均大于零。每个阶段的 25 次、权威精确检索与各缓存检索方式各自的 200 次中至少一次须测得正时长。保留时钟分辨率内的单次零读数参与排序。旧版 v1、v2 仍按各自口径汇总。
5. `summary.phaseP95Ns` 给出各阶段的独立 p95，不能相加当作整段 p95。`authorityP95Ns` 含重新投影，`exactP95Ns` 复用已发布的可见投影。`summary.widths` 分列召回、时延、工作步数和物化预算字节，p95 取 200 次中第 190 小值。顶层 `matches` 和 `recallAt10` 保留 `ef=64` 口径。`process.peakRssBytes` 是该规模下整个工作进程的峰值，不能归到某一搜索宽度。

## 七、在副本上演练导入、更正和回退

[供应商接入样例](../../crates/pavodb-knowledge/tests/supplier_updates.rs)在独立目录生成合成账本。运行 `cargo test --locked -p pavodb-knowledge --test supplier_updates --test supplier_recovery` 可与[按时点恢复的查询](../../crates/pavodb-knowledge/tests/supplier_recovery.rs)一同复查。

1. 将包含资格推理规则的账本复制到工作目录，按来源试导入第一份证书。确认预览不推进位置，按同一序号重复提交只生效一次。另存首批一致备份。
2. 跳过第二批直接撤权应被拒绝。按序更正证书有效期，分别在截止前一微秒和截止时刻核对文本、向量和推理证据。第三批撤权后，已有访客缓存不可再读。
3. 从首批备份另建回退副本。旧副本不能充当权威来源。重放一页后关闭，重开核对来源进度并继续，直到账本游标和权威位置完全一致。此时才切换到回退副本做只读验证。核对撤权后的历史读取和员工可用证明，逐字节确认原件及首批备份没有变化。

这里验证的是同一程序下的合成供应商副本。真实接入仍需核对用户身份来源、业务数据和目标程序对实际格式的读写能力。
