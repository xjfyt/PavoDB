# Relate 整库对照程序

> **维护提示** — 调整上游版本、方言转换、事务或结果编码时同步更新
> **最后验证** — 2026-12-19

## 一、目的与入口

`pavo-relate` 是 M1 路线 A 的本地实验程序。它直接调用 [Relate 1.2.0](https://docs.rs/crate/relate/1.2.0) 的连接与事务接口。选用这一版本以匹配工作区 Rust 1.98，禁用默认 Parquet 功能。独立二进制与路线 B 只交换 JSON Lines。以下命令用于演示，覆盖范围以集中验收记录为准。

```bash
cargo run --locked -p pavo-relate <<'JSONL'
{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))"}
{"id":3,"op":"prepare","query":"CREATE (:V {id:$x})"}
{"id":4,"op":"execute","handle":1,"params":{"x":42}}
{"id":5,"op":"execute","query":"MATCH (n:V) RETURN n.id ORDER BY n.id"}
{"id":6,"op":"close"}
JSONL
```

## 二、协议和数据

- `src/main.rs` 每行收取一个请求并回显 `id`。每个进程一次只打开一个数据库。`prepare` 校验转换后的语法并缓存文本，最多 256 个句柄，执行时交由上游重新绑定。关闭后句柄失效。
- `begin` 可选 `readOnly`，以引擎的 `EXPLAIN` 计划类型检查语句。每条隐式事务在结果编码后提交。显式事务的 `execute` 失败后必须 `rollback` 或关闭。调用 `commit` 提交显式事务。
- 查询先物化，`pageSize` 只控制返回行数。`more` 为真时使用 `fetch`。`cancel` 丢弃余页并回滚当前事务。同步协议无法打断正在计算的请求。
- `src/values.rs` 保留有符号整数、有限浮点数、布尔、空值、文本、列表、映射、单标签节点、边和路径。路径编码为 `nodes` 与 `relationships`。无法无损转换则拒绝该结果。

## 三、强类型建表边界

`src/ddl.rs` 把简单 `CREATE NODE TABLE`、`CREATE REL TABLE` 转换成单条原生 `ALTER CURRENT GRAPH TYPE ADD`。主键与属性类型交给引擎约束。类型子集为 `INT64`、`DOUBLE`、`STRING`、`BOOL`。只接收简单名称、单列主键和单组端点。多端点表会返回 `unsupported`。不维护另一份持久化目录。

其余查询按上游方言执行。Relate 的图类型允许存在额外标签或属性。Kuzu 目录内省、空值占位与循环路径语义均须另行验证。不要用此程序作为面向不可信输入的服务或直接打开其他数据库文件。

## 四、持久化与复核

`src/store.rs` 使用 `:memory:` 或专用目录。第一次打开时要求路径不存在且父目录已存在。目录内包含格式标志 `FORMAT` 和原生 `graph.rl`。先校验标志和原生库的只读打开，再允许重开写入。未识别文件或目录被拒绝。仅对可丢弃的合成数据执行故障注入。

使用 Full 提交策略，图与索引的逻辑字节上限为 128 MiB。快照、结果、工作区、映射和进程开销另计。集中验证入口为 `cargo test --locked -p pavo-relate`，然后把 `target/debug/pavo-relate` 交给差分运行器。
