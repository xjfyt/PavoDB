# PavoDB

> **维护提示** — 当前能力、限制和运行命令变化时更新
> **最后验证** — 2026-12-19

**PavoDB is an experimental embedded property graph database written in Rust.** Run a subset of Cypher in-process, reopen a local graph, or browse a read-only snapshot.

PavoDB 面向本地应用与知识图谱。当前为 **M1 原型**，支持强类型节点与多端点关系、参数化查询、路径遍历、显式事务和实验性磁盘快照。默认构建无需 C++ 图数据库、Python、前端或后台服务。

[文档中心](docs/README.md) · [Rust 接口](docs/10-developer-api/00-overview.md) · [查询范围](prototypes/language/README.md) · [迁移工具](tools/migration/README.md) · [实测与差异](docs/08-progress/02-m1-results.md) · [实施计划](docs/09-archive/plans/2026-12-19-roadmap.md)

## 一、运行一个图

安装 Rust 1.98.1。第一个示例返回两点环的三条路径终点 `[[1],[2],[2]]`。第二个示例建立一张包含文章、主题和证据的图。

```bash
cargo run --locked --example cycle
cargo run --locked --bin pavo -- :memory: < examples/knowledge.cypher
```

在全新临时目录保存示例并重开。最后一条命令可选，需要 Python 3.9+。打开终端输出的本机地址即可浏览快照。

```bash
cargo build --locked -p pavodb -p pavodb-runner
work=$(mktemp -d)
target/debug/pavo "$work/demo.pavo" < examples/knowledge.cypher
echo 'MATCH (p:Paper)-[:Cites]->(q:Paper) RETURN p.name, q.name' | target/debug/pavo "$work/demo.pavo"
python3 prototypes/hosts/viewer.py --ui viewer --runner target/debug/pavo-runner --database "$work/demo.pavo"
```

## 二、使用边界

- 仅使用可丢弃的合成数据或离线副本。当前磁盘格式会变更，每次提交保存整图，序列化快照上限 64 MiB。
- Kuzu 和 Ladybug 通过固定版本的独立进程做逻辑迁移。禁止将原生库文件直接交给 PavoDB 写入。没有通用 Cypher、ABI 或 Neo4j 兼容保证。
- [可选浏览器](prototypes/hosts/README.md) 面向可信单机，默认关闭。AtlasGraph 原客户端、容器与线上服务仍属后续工作。
- 版本 `0.0.0` 尚未发行。开发前请读[开发指引](AGENTS.md)、[检查命令](docs/06-build/01-local-checks.md)与[实施台账](docs/08-progress/01-status.md)。
