# PavoDB 进程运行器

> **维护提示** — 改动请求字段、错误阶段、事务语义或预算时同步调整示例和用例
> **对应代码** — [运行器](src/main.rs) · [语法缓存](src/cache.rs) · [用例](src/tests.rs)
> **最后验证** — 2026-12-27

## 一、启动与输入

从仓库根目录运行 `cargo run --locked -p pavodb-runner --bin pavo-runner`。向标准输入逐行发送 UTF-8 JSON，每行收到一个响应。该工具供可信本地测试进程使用，调用者能选择可读写文件路径。每次只打开一个库，使用新建的隔离目录或 `:memory:`。

```jsonl
{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"prepare","query":"UNWIND $ids AS x RETURN x"}
{"id":3,"op":"begin","readOnly":true}
{"id":4,"op":"execute","handle":1,"params":{"ids":[3,1,1]},"pageSize":1}
{"id":5,"op":"fetch","pageSize":2}
{"id":6,"op":"commit"}
{"id":7,"op":"close"}
```

成功响应包含 `id`、`ok`、`columns`、`rows`、`more` 和 `inTransaction`。第一个 `prepare` 成功时另返回 `handle: 1`，后续句柄由响应读取。失败响应包含 `id`、`ok: false`、`stage` 和 `error`。请求 ID 为整数或至多 128 字节的字符串。每行只接受一个对象，每一层对象的键在解开转义后都必须唯一，重复键、无法解析或缺少 ID 时返回空 ID 和 `protocol` 错误，不执行命令。

原始请求里的整数须符合 [JSON 整数范围](../../docs/10-developer-api/00-overview.md)。超界属于 `protocol`，不改变显式事务状态。能读出合法 `id` 时保留原编号。`9223372036854775808` 可作请求编号，普通 Cypher 语句引用这个值作为整数参数会触发 `bind`。输入检查覆盖整帧，参数绑定只检查被引用的值。客户端可能在发送前检查所有参数。

`open` 可选整数 `maxGraphBytes` 限定 v2 文件的逻辑记录总字节，打开和提交都检查。默认 268435456，最小 1，64 位平台最大 4294967296，32 位最大 268435456。参数不会写入文件，每次打开大库都要传入。`:memory:` 不接受此选项。上调前需预留整图、索引与事务的内存，详见 [Rust 接口](../../docs/10-developer-api/00-overview.md)。

`open` 可选布尔值 `missingParametersAsNull`，默认 `false`。设为 `true` 后按[缺参表达式合同](../../docs/10-developer-api/00-overview.md)处理，关闭连接即失效。显式空值和缺失键行为不同。命名空间过程仍要求有效的参数对象。

```jsonl
{"id":1,"op":"open","path":":memory:","missingParametersAsNull":true}
{"id":2,"op":"execute","query":"RETURN $x IS NULL AS absent"}
{"id":3,"op":"execute","query":"RETURN $x IS NULL AS absent","params":{"x":null}}
{"id":4,"op":"close"}
```

`open` 的可选布尔值 `ordinaryOnly` 默认关闭，供可信所有者照常离线检查原始文件。浏览器、MCP 等对外只读宿主应同时指定 `ordinaryOnly: true` 和 `readOnly: true`。缺少只读标志会在打开文件前返回 `protocol`。发现任一知识账本专用表将返回 `forbidden` 且不保留连接。此检查不授予普通图的行级权限。详见[投影与目录准入](../../docs/10-developer-api/01-projected-reads.md)。

## 二、事务和分页

- `execute` 传字符串 `query` 或整数 `handle`，二选一。`params` 默认空对象。可选字段省略时取默认值，参数对象内部可以包含空值。
- `begin` 默认打开写事务，`readOnly: true` 打开只读事务。显式事务的写入要在 `commit` 成功后才算提交。`prepare` 或 `execute` 发生语法、绑定、执行或预算错误后，立即丢弃未提交写入并释放读快照或写者。连接仍处于待回滚状态，仅接受 `rollback`、`cancel`、`close`。请求格式错误和无效句柄返回 `protocol`，不改变事务状态。
- `pageSize` 为正整数，默认一次返回全部行。`more` 为真时继续 `fetch`，可传新的页大小。未读完前禁止提交或执行下一条查询。分页基于已物化结果。只有当前游标保留未交付行，取完最后一页后释放游标。准备句柄和语法缓存不保留参数值、执行结果或事务快照。查询中的 `SKIP`、`LIMIT` 先决定结果行，`pageSize` 再限制单次交付行数。取消会清空待交付的行。再次使用原句柄时，按当前参数和快照重新绑定。
- `cancel` 丢弃未取完的结果并回滚当前显式事务。`rollback` 要求存在事务。`close` 可重复，清空句柄和未提交状态。进程内新连接不会复用旧句柄。
- 请求同步处理。`cancel` 仅在上一条请求结束后生效，无法打断正在执行的查询，也无法撤销已提交的写入。提交时连接丢失须先核查落盘状态。

## 三、边界与复核

请求行含换行最多 4 MiB。处理后仅复用容量不超过 64 KiB 的输入缓冲区，关闭连接时释放。每连接最多 64 个预编译句柄，文本总计最多 4 MiB。所有页合计按 `[columns,rows]` 的紧凑 JSON 计量，上限 16 MiB。自动提交写入在提交前检查该上限。此限额只约束协议结果，不保证查询期间进程内存峰值。

集中验证时运行 `cargo test --locked -p pavodb-runner`。用例覆盖分页与句柄隔离、取消回滚、非法协议、超长请求恢复、结果转义开销、语法缓存淘汰与写入回滚。

## 四、只读文件与分析调用

本地调试已关闭文件时发送下列请求。文件以下例的相对路径从进程工作目录解析。使用可信绝对路径更稳妥。单独设置 `existing:true` 只打开已有文件，拒绝创建新文件，仍可能写入。`existing:true` 和 `readOnly:true` 都不能用于 `:memory:`。`readOnly` 使用只读存储打开并禁止写事务。读请求可自动提交，也可以显式固定一个读快照。

```jsonl
{"op":"open","id":1,"path":"demo.pavo","existing":true,"readOnly":true}
{"op":"begin","id":2,"readOnly":true}
{"op":"execute","id":3,"query":"CALL pavo.procedures() RETURN *"}
{"op":"execute","id":4,"query":"CALL algo.pagerank($options) RETURN *","params":{"options":{"topK":5}}}
{"op":"rollback","id":5}
{"op":"close","id":6}
```

## 五、语法缓存与句柄回收

默认对 `execute.query` 使用连接内的语法缓存。相同 UTF-8 查询文本复用已解析语法，参数值可变化，每次仍按当前事务快照、目录和传入参数重新绑定并执行。空格、大小写和注释差异会产生不同的键。缓存保留查询文本及其中的字面量，建议将业务值通过 `params` 传入。打开时设置 `"cacheQueries":false` 可关闭自动缓存。

```jsonl
{"id":1,"op":"open","path":":memory:","cacheQueries":true}
{"id":2,"op":"execute","query":"RETURN $x AS x","params":{"x":1}}
{"id":3,"op":"execute","query":"RETURN $x AS x","params":{"x":2}}
{"id":4,"op":"prepare","query":"RETURN 1"}
{"id":5,"op":"cacheStats"}
{"id":6,"op":"closePrepared","handle":1}
{"id":7,"op":"clearCache"}
{"id":8,"op":"close"}
```

`cacheStats` 返回一行，本例为 `[true,1,14,1,1,0,0,1,8]`。按响应的 `columns` 读取各列。

| 列 | 含义 |
|---|---|
| `enabled` | 当前连接的自动缓存开关 |
| `entries`、`sourceBytes` | 缓存条数与原始查询文本 UTF-8 总字节数，最多 64 条及 256 KiB，超限淘汰最久未访问项 |
| `hits`、`misses` | 命中与未命中次数。语法解析失败计入未命中，不占用缓存或触发淘汰。解析成功后即使绑定或执行失败也可复用语法 |
| `bypasses` | 关闭自动缓存或单条文本超过 16 KiB 时直接解析的次数 |
| `evictions` | 为符合容量限制而淘汰的条数 |
| `preparedHandles`、`preparedBytes` | 显式预编译句柄数和对应的源文本总字节数，按第三节独立计量 |

`prepare` 和 `execute.handle` 不参与自动缓存。`closePrepared` 立即归还句柄及文本额度，之后再访问或释放该句柄返回 `protocol`。`clearCache` 清空自动缓存，保留计数和显式句柄。关闭连接后所有缓存和计数消失。结果尚未取完时先按第二节处理分页，再使用这三条命令。字节额度仅计量源文本，解析树和容器仍有额外开销。
