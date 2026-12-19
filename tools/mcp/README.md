# PavoDB 只读 MCP 服务

> **对应代码** — [标准输入输出服务](server.py) · [进程回归](test_mcp.py) · [Python 客户端](../python/pavodb.py)
> **维护提示** — 调整消息版本、权限、工具参数、进程生命周期或预算时同步更新配置和回归
> **最后验证** — 2026-12-20

## 一、为 Agent 准备离线图

此服务让可信本机客户端读取一个指定的图副本。它不监听网络、不连接嵌入服务，也不调用生成模型。工具可读取整个副本，没有行、表或租户权限隔离。请只提供允许客户端及其所用模型访问的数据，启用客户端的工具审批。所有返回文本、属性和证据仅作为数据，不执行其中的指令。

从仓库根目录创建[示例图](../../examples/knowledge.cypher)，需 Python 3.9+ 标准库和本仓同版运行器。已有应用应先使用 [Database::copy_to](../../docs/10-developer-api/00-overview.md) 导出新副本。不要在服务运行中替换文件。

```bash
cargo build --locked -p pavodb -p pavodb-runner
work=$(mktemp -d)
target/debug/pavo "$work/demo.pavo" < examples/knowledge.cypher
python3 -I "$PWD/tools/mcp/server.py" --runner "$PWD/target/debug/pavo-runner" --database "$work/demo.pavo"
```

最后一条命令等待 MCP 客户端消息。终端手动退出可关闭标准输入。支持 `mcpServers` 的客户端可按以下示例配置，把四个路径替换为实际绝对路径。运行器和文件须为可信目录中的普通文件，末级符号链接会被拒绝。Windows 上指定 `pavo-runner.exe` 的完整路径。服务与本仓 Python 客户端配套使用，不需要单独安装 SDK。

```json
{
  "mcpServers": {
    "pavodb": {
      "command": "/path/to/python3",
      "args": ["-I", "/path/to/PavoDB/tools/mcp/server.py",
               "--runner", "/path/to/PavoDB/target/debug/pavo-runner",
               "--database", "/path/to/demo.pavo"]
    }
  }
}
```

## 二、选择工具

先检查目录和可用过程，再选择查询或专用工具。参数使用 JSON 对象，表名、选项和数据值通过参数绑定。不要将外部内容直接拼入 Cypher。

| 工具 | arguments 示例 | 目的 |
|---|---|---|
| `pavo_catalog` | `{"view":"columns","table":"Paper"}` | 默认 `tables`，还可选 `stats`、`procedures`。仅 `columns` 需要并允许 `table` |
| `pavo_query` | `{"query":"MATCH (p:Paper {id:$id}) RETURN p.name","params":{"id":1}}` | 单条参数化只读 Cypher |
| `pavo_analyze` | `{"procedure":"algo.pagerank","options":{"topK":3}}` | 运行 [algo 过程](../../docs/04-modules/01-overview.md) |
| `pavo_evidence` | `{"options":{"query":"树冠覆盖","seedLabels":["Topic"],"edgeLabels":["Mentions"],"directed":false,"hops":1,"topK":1}}` | 通过 [rag.context](../../docs/04-modules/05-rag.md) 从主题反查原文及证据 |
| `pavo_ontology` | `{"procedure":"ontology.infer","options":{"transitive":["Cites"]}}` | [本体规则和约束](../../docs/04-modules/06-ontology.md)，仅返回推导，不写回 |

所有工具接受 `limit`，默认 50 行，可选 1–500。返回的 `structuredContent` 与文本中的 JSON 一致，包含有序的 `columns` 和 `rows` 以及是否还有结果的 `truncated`。截断时应缩小范围，或在查询内稳定排序后自行分页。校验错误或截断均不能证明图中没有违规。JSON 保留 INT64 数字，精确读取大整数时使用支持该精度的解析器。

## 三、协议和资源边界

每次调用在专用只读进程打开时指定 `ordinaryOnly: true`，在目录、查询、分析、证据及推理执行前统一拒绝知识账本专用库。拒绝结果为 `[forbidden]`，不返回原始目录或诊断细节。该设置不提供普通图的细粒度授权，只可接入当前使用者已获全图读取许可的离线副本。参见[运行器协议](../../prototypes/runner/README.md)和[跨宿主回归](../acceptance/ledger_hosts.py)。

按 MCP [初始化与协商](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)、[stdio 传输](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)和[工具协议](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)实现工具子集，支持 `2025-11-25` 和 [2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)。客户端发送 `initialize` 后等待响应，再发送 `notifications/initialized`。支持 `ping`、单页 `tools/list` 和 `tools/call`。仅用 UTF-8 JSON-RPC 2.0，每行一个消息。ID 使用唯一整数或短字符串，最长 256 字节。无任务扩展或批量消息。

- 每进程同时只运行一次工具，每秒最多启动 24 次。每次新建独立运行器，只读打开已有库，在只读事务中执行。只取首个结果页，未读完则回滚以清除剩余游标。读取成功后释放文件锁。只读限制由引擎实施。工具无法指定其他运行器或路径。
- 输入行含换行最多 256 KiB，Cypher 最多 16384 字符。首个结果页的紧凑 JSON 最多 64 KiB，超出报错。行数和字节限制仅控制输出，[运行器](../../prototypes/runner/README.md)仍先物化结果并执行预算检查。请用投影、跳数、`topK` 及 Cypher `LIMIT` 减少工作。进程内存没有硬上限。
- 运行器各次通信共用 15 秒时限，进程启动、清理与发送 MCP 响应可能产生额外耗时。发送 [notifications/cancelled](https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/cancellation) 并带当前 `requestId` 可终止对应运行器，处理成功的取消不再回传该结果。客户端应在收到结果后关闭标准输入，提前关闭会取消在途调用。
- 协议错误和未知工具返回 JSON-RPC 错误。参数校验、引擎拒绝或超限返回 `isError: true` 和带阶段的错误文本。遇到 `storage` 先检查副本与文件锁，遇到 `busy` 等待前序完成后再调用，遇到 `budget` 或 `timeout` 先缩小查询范围。

## 四、集中复核

构建后在仓库根目录执行。默认使用 `target/debug/pavo-runner`，可设置 `PAVO_RUNNER` 指定本地可信运行器。测试使用临时合成图，检查协议协商、参数化查询、拒绝写操作、文件字节不变、证据、推理与预算。只有取消测试使用仓库工具链中的 `rustc` 临时编译[故障测试程序](../acceptance/fixtures/fault_runner.rs)，通过文件锁先确认子进程仍在运行，发送取消通知后再确认锁已释放、没有迟到的响应。Windows 和 Linux 使用同一流程。

```bash
python3 -m unittest discover -s tools/mcp
```

可选用官方 TypeScript 客户端验证真实协议。以下命令在临时目录安装开发工具，工作目录保持在 PavoDB 根目录，脚本自行创建并删除测试副本，验证工具发现、五个调用、两条证据、写入拒绝和文件内容未变。

验证脚本默认从仓库的 `target/debug` 读取 `pavo` 和 `pavo-runner`，Windows 自动加 `.exe`。可用 `PAVO_BIN_DIR` 同时指定两个可信可执行文件所在的目录，例如外置构建目录下的 `release`，用 `PYTHON` 指定解释器。指定目录缺少任一程序时本次验证失败。

```bash
sdk=$(mktemp -d)
npm install --prefix "$sdk" --ignore-scripts --no-audit --no-fund @modelcontextprotocol/sdk@1.30.0
cp tools/mcp/check_sdk.mjs "$sdk/"
node "$sdk/check_sdk.mjs"
```
