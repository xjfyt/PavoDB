# 模块总览

> **对应代码** — `crates/pavodb`、`prototypes/`、`tools/`
> **维护提示** — 增删模块或出现实际依赖边时同步更新
> **最后验证** — 2026-12-19

## 一、一次查询

[会话](../../crates/pavodb/src/lib.rs) 解析单条语句，识别写操作，取得适当视图，再针对本次参数和目录绑定。DDL 与目录内省由会话处理，读操作直接借用快照，更新操作仅访问写者的私有图。执行层没有独立提交权限。自动事务在执行和预算检查成功后提交，显式事务交由调用者决定。

| 入口 | 所有权与职责 |
|---|---|
| [公共合同](../../prototypes/contracts/README.md) | 语法树、值、错误、预算、图约束、主键与双向索引 |
| [解析](../../prototypes/language/README.md) | UTF-8 偏移、单句边界与有界表达式 |
| [绑定](../../prototypes/binder/README.md) | 目录、类型、作用域、参数、通配列展开 |
| [执行](../../prototypes/execution/README.md) | 主键查找、过滤、路径、变更、聚合与结果物化 |
| [持久化](../../prototypes/storage/README.md) | 写者互斥、读快照、文件锁、同步发布和重开校验 |

## 二、隔离的工具

[JSONL 运行器](../../prototypes/runner/README.md) 和 [Relate 对照](../../prototypes/adapter/README.md) 各自独占数据库。[差分验证](../../tools/conformance/README.md)、[迁移](../../tools/migration/README.md)、[故障和基准](../../tools/bench/README.md) 通过子进程调用。[可视化](../../prototypes/hosts/README.md) 只在启动时加载一次快照。工具均不进入 Rust 嵌入库的正常依赖图。
