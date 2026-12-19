# 宿主与工具

> **对应代码** — `crates/pavodb/src/bin/pavo.rs`、`prototypes/runner` 与 `prototypes/hosts`
> **维护提示** — 新增宿主、分发形式或 AtlasGraph 对接行为时更新
> **最后验证** — 2026-12-19

## 一、桌面与开发工具

- Rust 库是默认入口。[会话](../10-developer-api/00-overview.md) 在宿主进程内执行，不监听网络。同步 API 可能阻塞，异步应用应交给合适的工作线程。
- `pavo [路径]` 读取标准输入，每行一条语句，输出列名与行的 JSON。默认内存库。`:begin`、`:commit`、`:rollback` 必须独占一行。首个错误终止脚本，未提交事务在退出时丢弃，已提交写入保留。可用[文章图脚本](../../examples/knowledge.cypher)起步。
- [MCP](../../tools/mcp/README.md) 用于本机 Agent 只读访问副本。服务不启动 HTTP。使用 [Python](../../tools/python/README.md)、[TypeScript](../../tools/typescript/README.md) 或 [RDF 工具](../../tools/rdf/README.md) 时，应显式选择可写工作库和只读副本。
- [pavo-runner](../../prototypes/runner/README.md) 在可信本地进程间使用 JSONL，支持参数、句柄、事务及结果分页。不要直接开放给网络。文件路径由调用者选择。

## 二、浏览器

[启动与协议](../../prototypes/hosts/README.md) 使用 Python 标准库。默认仅提供健康检查，显式选择 `--ui viewer` 后，从新建小图库的关闭副本加载只读查询结果。HTTP 请求只能使用固定模板，不能传 Cypher、路径或写操作。服务只监听本机，无登录和租户隔离，禁止将其暴露到公网。

## 三、AtlasGraph 本机调试

可选使用带 `docs/07-user-guide/06-pavodb.md` 的 AtlasGraph 源码。该功能已在独立本地工作区联调，不随 PavoDB 分发。按宿主说明安装依赖并构建 Web 前端，配置 `ATLAS_PAVO_RUNNER` 和 `ATLAS_PAVO_DATABASE` 为同版运行器与已关闭副本的绝对路径。仅在 `HOST=127.0.0.1`、`ATLAS_MODE=viewer` 下使用，勿同时配置 Neo4j 连接。无账号隔离，不能对外服务。

调试器支持参数化只读 Cypher、查询阶段、结果表格、画布邻居、PageRank 和 GraphRAG 示例。可从 `rag.context` 和 `algo.dijkstra`、`algo.k_shortest` 的表格回查实际节点、关系方向与证据，再返回原结果。回查最多 256 跳，要求 ID 为精确的安全整数。每个请求单独启动运行器，按只读文件和只读事务两层执行，耗时包含排队和重新打开。使用新副本后重新启动宿主。未验证容器和远程认证。后续方案见[宿主设计](../09-archive/specs/2026-12-19-hosts-design.md)。
