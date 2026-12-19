# 按可见范围读取

> **对应代码** — [投影](../../crates/pavodb/src/projection.rs) · [回归](../../crates/pavodb/tests/projection.rs)
> **维护提示** — 范围选择、字段、预算、过程或 ID 分配规则变化时同步
> **最后验证** — 2026-12-20

## 一、构造只读事务

由可信宿主按已认证身份决定权限，客户端不能直接选择范围。`Session::begin_projected(&tables, &budget)` 从一个已提交快照构造独立只读事务。表名必须精确匹配。每个 `ProjectedTable` 显式列出可读字段 `fields` 及源记录上的 `equals` 条件，所有条件按对应列类型同时相等才可见。空条件允许该表全部记录。条件可使用不输出的字段，拒绝 NULL、类型不符和未知字段。节点表须显式准入主键。关系表至少需要一对已准入的端点类型，只复制两端实体均可见且关系本身符合条件的边。空映射提供无表空图。

```rust
use pavodb::{Budget, Database, Params, ProjectedTable, Result, json};
use std::collections::BTreeMap;

fn read(db: &Database) -> Result<()> {
    let mut s = db.session();
    let budget = Budget::default();
    let tables = BTreeMap::from([("Doc".into(), ProjectedTable {
        fields: ["id".into(), "title".into()].into(),
        equals: Params::from_iter([("team".into(), json!("A"))]),
    })]);
    s.begin_projected(&tables, &budget)?;
    let q = s.prepare("MATCH (d:Doc) RETURN d.title")?;
    s.run_with_budget(&q, Params::new(), &budget)?;
    s.commit()
}
```

绑定、逻辑计划、查询、聚合、索引、统计、算法、检索及推理都读取该视图。投影重新分配连续物理 ID，先节点后关系。因此 `_id`、`_src`、`_dst` 和证明中的编号只在本事务内有效。后续操作请用类型化业务键。过滤前已建的索引句柄不能跨投影使用。投影需要扫描源图并按预算重新物化，失败时不安装部分视图。预算消耗和时延可能随源图大小改变。

## 二、宿主责任

普通图宿主通过 `Session::require_ordinary_catalog()` 检查当前目录。检查使用 `show_tables()`，无法识别表名或发现 `PavoKnowledgeMeta`、`PavoKnowledgeCommit` 任一表时拒绝。表名比较忽略 ASCII 大小写。宿主应在对外服务前及提交每次不可信写入之前检查，失败即丢弃会话。此方法自身不会回滚。投影构造还直接校验选定快照的完整目录，范围中未列出的专用表也会触发拒绝。可信文件所有者仍可使用原始文件 API 离线检查和备份。

`Prepared::procedures()` 供宿主核对每个已解析的调用名，含大小写原文、目录内省和所有 UNION 分支。过程许可、连接鉴权、超时与撤权由宿主实施。授权必须在输出和提交前复核。快照固定后源记录修改不会重写旧快照，行级撤权需要同时作废旧事务。

该方法仅限制本次事务。投影构建失败、回滚、提交或权限变化时必须丢弃会话或重新按新的授权开启投影。原始 `Database`、新会话和无事务的查询仍有整库能力。不得把库句柄、不受控查询入口、宿主文件路径或持久索引直接交给不受信的调用方。
