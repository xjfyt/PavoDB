# Rust 开发者接口

> **对应代码** — `crates/pavodb/src/lib.rs` 与 `crates/pavodb/tests/sessions.rs`
> **维护提示** — 公开类型、查询方言、错误与资源语义变化时更新
> **最后验证** — 2026-12-19

## 一、进程内调用

当前为 M1 实验 API。在本仓根目录执行 `cargo run --locked --example cycle`。其他工程可通过 Cargo 路径依赖引入 `crates/pavodb`。一个 `Database` 可以克隆并创建多个会话。最后一个句柄和关联事务结束后释放文件锁。

```rust
use pavodb::{Database, Params, Result, json};

fn main() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))", Params::new())?;
    let insert = s.prepare("CREATE (:V {id:$id})")?;
    s.run(&insert, Params::from_iter([("id".into(), json!(7))]))?;
    let result = s.execute("MATCH (v:V) RETURN v.id AS k", Params::new())?;
    assert_eq!(result.columns, ["k"]);
    assert_eq!(json!(result.rows), json!([[7]]));
    Ok(())
}
```

`prepare` 缓存解析结果。`run` 在每次执行前按新快照和参数重新绑定。`Output` 的列名和行保留顺序及重数，无 `ORDER BY` 的行序不作保证。类型使用 JSON 值，属性支持 INT64、DOUBLE、BOOL、STRING 和非主键 NULL。节点含 `_id` 和 `_label`，边另含 `_src` 与 `_dst`，路径含 `_nodes` 与 `_rels`。物理身份不可作为跨库业务键。

## 二、事务与失败

- `Database::open(path)` 只接受新路径或本版本文件。读事务 `begin(true)` 固定快照。写事务 `begin(false)` 可读己写，已有写者时立即报错。不可嵌套。
- `execute` 和 `run` 默认自动提交。显式事务中执行失败后只能 `rollback` 或放弃会话。单独调用 `prepare` 只解析文本。显式事务的 `commit` 同步发布，放弃会话丢弃未提交数据。
- `run_with_budget` 接受 `&Budget`。可将克隆传给其他线程调用 `cancel`。执行在检查点停止，提交开始后不支持中断。预算按次新建，克隆共享计数。
- `Error.stage` 区分 `parse`、`bind`、`constraint`、`transaction`、`execute`、`unsupported`、`budget`、`cancelled`、`storage`。进程协议另有 `protocol`。提交结果不明时关闭并重开核对，勿自动重放写入。

## 三、方言

参阅[解析范围](../../prototypes/language/README.md)和[遍历规则](../../prototypes/execution/README.md)。内省入口为 `CALL show_tables() RETURN *`、`CALL table_info('V') RETURN *` 和 `CALL show_connection('E') RETURN *`。表序号按当前目录排序生成。聚合支持顶层 count、sum、avg、min、max、collect。缺参数在绑定时报错，与原版的已知差异见[实测记录](../08-progress/02-m1-results.md)。
