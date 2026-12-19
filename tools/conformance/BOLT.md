# Neo4j 官方驱动与 Bolt 行为基线

> **对应代码** — [运行入口](bolt.py) · [隔离参考进程](bolt_reference.py) · [离线回归](test_bolt.py)
> **维护提示** — 驱动版本、协议、事务边界、验证目标或证据字段变化时复核
> **最后验证** — 2026-12-20

## 一、验证目的

本工具用 Neo4j 官方 Python 驱动记录一个本机 Neo4j 实例的行为。PavoDB 尚未提供 Bolt 服务，报告始终明确写入 `pavodb.status=unsupported`。检查 Cypher 返回值的一致性另见[双端语义对照](README.md)。两组结果单独计数。

## 二、隔离与执行

离线回归用 Python 标准库模拟驱动、异常和事务，仅验证脚本逻辑。

```bash
python3 tools/conformance/test_bolt.py
```

真实参考验证限一次性本机测试实例。准备数据库名为 `pavotest` 的独立空库、仅供本次验证的 `neo4j` 账号和密码，确保无其他写入者。不要连接用户数据库、共享实例、代理、集群或端口转发。测试环境须启用密码认证并允许读取数据库信息及测试读写。工具只固定直连 `bolt://127.0.0.1`，默认端口 7687。

在独立虚拟环境中安装可选驱动。通过本机保密方式仅为本次进程注入 `PAVO_NEO4J_TEST_PASSWORD`，不把值写入命令行、源码或报告。报告文件必须不存在。

```bash
python3 -m pip install 'neo4j>=5.26,<7'
python3 tools/conformance/bolt.py --neo4j-local --neo4j-port 7687 --report bolt-reference.json
```

每个事务先用 [db.info()](https://neo4j.com/docs/operations-manual/current/procedures/built-in-procedures/) 核对实际库名，再检查全库节点数为零。最后一项执行一次显式提交，只删除同一语句中刚绑定的合成节点。脚本没有清库、创建数据库或清理其他记录的路径。测试会产生内部标识、标签令牌、属性键或事务日志等痕迹。参考子进程限时 120 秒，事务超时设置为 10 秒。出错或超时后保留脱敏报告，丢弃测试实例，不凭超时推断提交已回滚。

## 三、检查项与判据

使用驱动的[显式事务接口](https://neo4j.com/docs/python-manual/current/transactions/)。任一项失败就停止，避免在未知状态下继续写入。

| 检查项 | 独立断言 |
|---|---|
| `parameters` | [参数类型](https://neo4j.com/docs/python-manual/current/data-types/)往返保留空值、布尔、64 位有符号整数两端、浮点、Unicode、字节数组及嵌套列表与映射。逐层比较，整数与布尔不混同 |
| `paged-stream` | 设置 `fetch_size=1`，消费 4 行排序结果，核对列、顺序和重复项 |
| `rollback` | 事务内写入并读到唯一节点，回滚后在同一会话新事务检查零节点 |
| `error-recovery` | 事务写入后故意缺参，检查[错误码](https://neo4j.com/docs/status-codes/current/errors/all-errors/) `Neo.ClientError.Statement.ParameterMissing`。回滚后同一会话可开新事务且库中无节点 |
| `commit-bookmark` | 创建与删除计数各一，提交前再次确认空库。提交返回非空[书签](https://neo4j.com/docs/python-manual/current/bookmarks/)，传入另一会话复查零节点 |

报告记录 UTC 时间、参考脚本摘要、驱动版本、服务器版本、协商的协议版本和逐项状态。退出 0 要求 `referencePassed=true`，表示上述五项参考行为均通过。非零时查看 `blocked`、`difference`、`timeout` 和 `not-run`。工具不保存密码、书签内容、数据库名称核对时获取的其他名称或驱动原始诊断。

证据限于驱动可观察的结果。新事务可能使用另一条连接，未逐帧验证 [Bolt 消息](https://neo4j.com/docs/bolt/current/bolt/message/)或 RESET。净零提交不证明持久写入在重启后可见。未覆盖路由、TLS、认证负例、故障切换、集群因果一致性或其他语言驱动。
