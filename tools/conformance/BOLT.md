# Neo4j 官方驱动与 Bolt 行为基线

> **对应代码** — [参考入口](bolt.py) · [隔离参考进程](bolt_reference.py) · [离线回归](test_bolt.py) · [PavoDB 进程验证](bolt_candidate.py)
> **维护提示** — 驱动版本、协议、事务边界、验证目标或证据字段变化时复核
> **最后验证** — 2026-12-20

## 一、验证目的

参考入口用 Neo4j 官方 Python 驱动记录一个本机 Neo4j 实例的行为，报告写入 `pavodb.status=not-run`。[PavoDB 服务](../../docs/11-hosts/02-bolt.md)使用单独的候选进程和判据。检查 Cypher 返回值的一致性另见[双端语义对照](README.md)。各组结果单独计数。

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

## 四、PavoDB 真实驱动验证

在新虚拟环境准备 [neo4j 6.0.3](https://pypi.org/project/neo4j/6.0.3/)。候选脚本只启动传入的本地可执行文件，使用临时目录、随机测试凭据、回环随机端口和新报告。不得传入共享数据库。Windows 用 `.exe` 路径并保留真实控制台以便子进程接收 Ctrl+Break。

```bash
python3 -m pip install neo4j==6.0.3
cargo build --locked -p pavodb-server
python3 tools/conformance/bolt_candidate.py --server target/debug/pavodb-server --report bolt-client.json
```

| 项目 | PavoDB 5.4 直连判据 |
|---|---|
| 版本和认证 | 必须识别为 PavoDB，精确协商 Bolt 5.4，错凭据和不同逻辑库拒绝 |
| 参数和分页 | 同一驱动保留有符号整数边界、有限浮点、布尔、空值、嵌套值、UTF-8、跨块字符串、顺序和重复行。字节数组及非有限浮点必须明确拒绝。显式事务可交错读取两个结果 |
| 事务 | 先按 PavoDB 方言建表。验证丢弃余行仍提交、主动回滚、缺参及冲突后恢复、只读请求拒写、执行和编码预算、超时释放写者、提交后重开。书签为空，传入非空书签必须报错 |
| 可见范围 | 单连接池切换身份，校验实体和字段、关系、统计、过程、算法、检索和证明。变更筛选字段后旧分页不能继续交付。换策略后撤销旧身份 |

完整构建验证 23 项。使用 `cargo build --locked -p pavodb-server --no-default-features` 后，脚本追加 `--no-analytics`，只执行 20 项，另外三项保持 `not-run`。报告含平台、脚本摘要、服务二进制摘要、驱动与协议版本。失败后未执行项保持 `not-run`，错误信息仅保留固定判据或错误类型。两种模式的 `passed` 只适用于已选模式。

Windows 11 x64、Python 3.13.7、官方驱动 6.0.3 的 K2 独立验证中，默认功能 debug 和 release 各 23 项通过，无默认功能 debug 20 项通过、3 项未运行。与[独立参考](../../docs/08-progress/08-disk-cypher.md)相同的排序、回滚效果与缺参错误码得到验证。字节数组、书签、写入计数、原生图值和免建表语法与参考端有差异。原始消息和连接中断另跑[协议脚本](../../crates/pavodb-server/tests/bolt_smoke.py)。本验证不代表完整 Neo4j、Bolt 5.8 或其他驱动兼容。
