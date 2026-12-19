# 宿主与工具

> **对应代码** — `crates/pavodb/src/bin/pavo.rs`、`prototypes/runner` 与 `prototypes/hosts`
> **维护提示** — 新增宿主、分发形式或 AtlasGraph 对接行为时更新
> **最后验证** — 2026-12-19

## 一、桌面与开发工具

- Rust 库是默认入口。[会话](../10-developer-api/00-overview.md) 在宿主进程内执行，不监听网络。同步 API 可能阻塞，异步应用应交给合适的工作线程。
- `pavo [路径]` 读取标准输入，每行一条语句，输出列名与行的 JSON。默认内存库。`:begin`、`:commit`、`:rollback` 必须独占一行。首个错误终止脚本，未提交事务在退出时丢弃，已提交写入保留。可用[文章图脚本](../../examples/knowledge.cypher)起步。
- [pavo-runner](../../prototypes/runner/README.md) 在可信本地进程间使用 JSONL，支持参数、句柄、事务及结果分页。不要直接开放给网络。文件路径由调用者选择。

## 二、浏览器

[启动与协议](../../prototypes/hosts/README.md) 使用 Python 标准库。默认仅提供健康检查，显式选择 `--ui viewer` 后，从新建小图库的关闭副本加载只读查询结果。HTTP 请求只能使用固定模板，不能传 Cypher、路径或写操作。服务只监听本机，无登录和租户隔离，禁止将其暴露到公网。

## 三、AtlasGraph 本机调试

可选使用带 `docs/07-user-guide/06-pavodb.md` 的 AtlasGraph 源码。该功能已在独立本地工作区联调，不随 PavoDB 分发。按宿主说明安装依赖并构建 Web 前端，配置 `ATLAS_PAVO_RUNNER` 和 `ATLAS_PAVO_DATABASE` 为同版运行器与已关闭副本的绝对路径。仅在 `HOST=127.0.0.1`、`ATLAS_MODE=viewer` 下使用，勿同时配置 Neo4j 连接。无账号隔离，不能对外服务。

调试器支持参数化只读 Cypher、查询阶段、结果表格、画布邻居、PageRank 和 GraphRAG 示例。每个请求单独启动运行器，按只读文件和只读事务两层执行，耗时包含排队和重新打开。使用新副本后重新启动宿主。未验证容器和远程认证。后续方案见[宿主设计](../09-archive/specs/2026-12-19-hosts-design.md)。
