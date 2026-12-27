# 可保存的全文与向量索引

> **对应代码** — [会话接口](../../crates/pavodb/src/index.rs) · [倒排表与文件](../../crates/pavodb-analytics/src/index.rs) · [HNSW 图](../../crates/pavodb-analytics/src/index/hnsw.rs)
> **维护提示** — 索引格式、快照约束、排序、预算或查询参数变化时更新
> **最后验证** — 2026-12-27

## 一、使用方式

适用于 Rust 应用在一份已提交图上反复搜索同一张节点表。默认启用 `analytics`。需要按关系、时间或多张表动态过滤，或使用 Cypher、Python、MCP 时，使用[图检索过程](05-rag.md)。这些过程继续采用扫描。数据库不会自动建立、加载或更新外部文件。

下例假设 `Paper` 表有 `title STRING`、`embedding STRING`。向量以 JSON 数组文本存入，使用同一模型和维度。只查文本时把 `Some("embedding")` 换成 `None`，同时去掉查询中的 `vector`。需要完整可运行示例，执行 `cargo run --locked --example indexed_search`。

```rust
use pavodb::{Budget, Database, Params, Result, json};

fn search(db: &Database) -> Result<()> {
    let mut s = db.session();
    s.begin(true)?;
    let index = s.build_search_index(
        "Paper", &["title"], Some("embedding"), &Budget::default()
    )?;
    let options = Params::from_iter([
        ("query".into(), json!("树冠覆盖")),
        ("vector".into(), json!([0.3, 0.1, 0.8])),
        ("topK".into(), json!(5)),
        ("ef".into(), json!(64)),
    ]);
    let hits = s.search_index(&index, options, &Budget::default())?;
    let ids: Vec<_> = hits.rows.iter().map(|row| row[0].clone()).collect();
    let papers = s.execute(
        "MATCH (p:Paper) WHERE id(p) IN $ids RETURN id(p), p.title",
        Params::from_iter([("ids".into(), json!(ids))]),
    )?;
    println!("{:?}", papers.rows);
    s.rollback()
}
```

回查行并不保证检索排名，按 `nodeId` 关联原结果。读事务保持同一版本。自动提交模式下每次操作取当前快照，图提交后旧句柄会被拒绝。未提交写事务不能使用索引。索引 API 错误不会使读事务失效，Cypher 的错误处理沿用会话约定。

要测一次实际构建，可将 `build_search_index` 换成参数相同的 `build_search_index_with_timing`。成功返回 `(SearchIndex, IndexBuildTiming)`。五段 `Duration` 分别为 `extract` 输入提取、`embeddings` 向量解码与归一化、`lexical` 词项与倒排、`hnsw` 邻接建图、`finalize` 汇总元数据。计时不含取得快照和写文件。仅在阶段边界采样时钟，普通构建不启用计时。超限或取消时没有可用的半成品。普通构建、计时构建和重开索引在入口与汇总完成时都检查取消。空表没有逐行扣费，也会响应取消。已取消的重开请求在读取路径前返回 `cancelled`。

## 二、选项与代价

- 单表最多 32 个去重文本列，允许只建向量索引。字段须已声明，非空值须为字符串。分词、BM25 和向量归一化与扫描共享规则。向量维度 1–4096，单条编码上限 256 KiB，非有限值、零向量、维度不符均拒绝。
- 查询至少提供 `query` 或 `vector`。`topK` 默认 5，范围 1–1000。`ef` 仅适用于向量，默认取 64 与 topK 中的较大值，上限 1000000，不得小于 topK。返回 `nodeId, score, bm25, cosine`，并列时物理 ID 小者优先。
- HNSW 采用固定插入顺序与种子，每层每点最多 8 条近邻出边，构建宽度 48，最多 9 层，底层额外保留相邻序号通路。单路使用原分值。混合查询对词法命中和向量候选分别计名次，按 `1/(60+rank)` 求和，未命中通道的分值列为 NULL。低 ef 可能遗漏近邻，也会影响混合排名。提高 ef 增加访问量。向量数不超过 ef 时底层可以遍历所有向量。
- 检索时复用分词结果和向量邻接。构建、验证和搜索仍需内存和工作预算，尤其要计算高维向量的代价。可使用 `Budget::new` 指定工作和累计分配估算。见[合成召回对照](../../crates/pavodb/examples/indexed_search.rs)。

建图时对已连入图的向量复用分代访问标记。查询用哈希集合判断是否访问过当前向量，扩展顺序只取决于候选队列和邻接顺序。每层优先扩展最佳候选。保留集满后，新命中若优于最弱项就直接替换它，分数相同仍比较身份。

在一次构建或单次检索内部，各层复用堆的存储空间，重新开始时清空队列。建图按原宽度完成遍历，再选出最多 8 个近邻并排序。查询保留实际搜索宽度内的结果。两种路径按原有步数和字节规则记账。单路检索只保留所需的输出行，混合检索先对各通道的全部候选做排名融合，不能各自截断到 `topK`。构建计时、保存与排序对照见[会话回归](../../crates/pavodb/tests/index.rs)。需要比较本地两个提交时，用[独立构建与双向重开](../../tools/bench/README.md)检查同分次序、得分和索引文件字节。

## 三、文件与失效

`index.save(new_path)` 只创建新文件，使用 `session.open_search_index(path, &Budget::default())` 在当前图重新核对表、字段、物理 ID、参与检索的文本与向量，然后恢复倒排表和邻接。空文本和缺失文本等效。加载需扫描该表，向量重新归一化。不相关的实体变化后可以重新验证复用。索引字段改变时重新构建到新路径，成功后由应用切换。

`PAVOIDX1` 索引文件有效载荷上限 64 MiB，内含原文和向量，必须按数据库同等权限管理。文件的简单校验和只能发现意外损坏。只加载本机可信索引，禁止把查询参数当作路径。保存不属于数据库提交，失败可能留下半成品。数据库备份和 `copy_to` 不包含索引，删除独立的派生文件后可重建。见[重开、过期、隔离与取消测试](../../crates/pavodb/tests/index.rs)。
