# Node.js 与 TypeScript 客户端

> **对应代码** — [会话、事务与多批预览](pavodb.ts) · [JSONL 传输](wire.ts) · [检索示例](graphrag.ts) · [集成测试](pavodb.test.ts) · [磁盘会话](disk.ts) · [分页与提交故障测试](disk.test.ts) · [多批预览测试](import.test.ts)
> **维护提示** — 变更运行器版本、文件打开、整数、事务、分页或子进程语义时同步更新
> **最后验证** — 2026-12-27

## 一、运行示例

本开发版使用 Node.js 24+ 的原生 TypeScript 支持和内置模块。客户端通过标准输入输出与同一检出的 [pavo-runner](../../prototypes/runner/README.md) 通信。直接从仓库根目录运行，无需安装 npm 依赖。

```bash
cargo build --locked -p pavodb-runner -p pavodb
node tools/typescript/graphrag.ts
node --test tools/typescript/pavodb.test.ts tools/typescript/disk.test.ts tools/typescript/import.test.ts
```

示例构建内存图，以“树冠覆盖”为主题起点，返回两篇文章和“图 1”“第 6 页”。示例与普通会话测试默认使用本仓 `target/debug/pavo-runner`，可用 `PAVO_RUNNER` 覆盖。按需会话和多批预览测试默认使用 `target/debug/pavo`，可用 `PAVO_CLI` 覆盖。接入外部项目请显式传递可信的程序路径。将 `pavodb.ts`、`wire.ts` 和 `disk.ts` 放在同一目录，使用 ESM 加载。`pavodb.ts` 会加载磁盘模块，即使只使用普通会话也需要这三个文件。本目录尚未发布到注册表。

## 二、使用会话

下例在仓库根目录的 ESM 文件中使用参数写入和查询。每个会话独占一个运行器进程，结束时等待 `close()` 释放进程与文件锁。

```typescript
import { Session } from "./tools/typescript/pavodb.ts";

const db = await Session.open({ runner: "./target/debug/pavo-runner" });
try {
  const add = await db.prepare("CREATE (:Paper {id:$id, name:$name})");
  await db.write(async tx => {
    await tx.query("CREATE NODE TABLE Paper(id INT64 PRIMARY KEY, name STRING)");
    await tx.query(add, { id: 9223372036854775807n, name: "城市树木调查" });
  });
  const result = await db.query("MATCH (p:Paper) RETURN p.id, p.name", {}, 100);
  console.dir(result.rows);
  console.dir(await db.call("rag.search", { query: "树木" }));
} finally {
  await db.close();
}
```

| 打开选项 | 用途 |
|---|---|
| 省略 `path` 或使用 `:memory:` | 临时内存图 |
| `path` 与 `create: true` | 新建可写文件，拒绝覆盖已有路径 |
| 仅指定 `path` | 默认只读打开已关闭的现有文件，不创建或恢复 |
| `path` 与 `readOnly: false` | 可写打开已有文件，仍须显式调用 `write` 才能写入 |
| 文件路径与 `maxGraphBytes: 64 * 1024 ** 2` | 将本次 v2 打开和提交的逻辑容量限制为 64 MiB，内存图不接受此选项 |

`maxGraphBytes` 要求正整数 `number`，最大 4 GiB，32 位运行器最大 256 MiB。省略或传入 `undefined` 时不发送此字段，沿用运行器默认值 256 MiB。v1 仍只读且上限为 64 MiB。容量统计目录、节点和关系的 JSON 值字节总数，单条值仍限 8 MiB，文件总大小和进程内存另计。上限不会写入文件，扩大容量后重开需指定足够的上限。超限会在打开或提交时返回 `storage`。提交出错后会话关闭，重新打开核对已提交记录。

使用可信本地目录和离线测试副本。普通路径检查与运行器打开是两个操作，不能替代目录隔离。不要让应用用户选择二进制文件。

## 三、事务、分页与精度

- `query(statement, params?, pageSize?)` 和 `call(name, options?, pageSize?)` 自动使用只读事务。`read(async tx => …)` 固定读快照。`write(async tx => …)` 成功结束才提交。回调抛错、返回时仍有查询执行或任一 `tx` 查询失败均回滚，即使回调自行捕获查询错误。
- 同一会话串行调用。回调中只用 `tx.query` 和 `tx.call`，逐条 `await`。禁止并行共用、嵌套或在回调外复用 `tx`。在事务外调用 `prepare`，句柄仅在原会话有效，最多 64 个。分析过程传入内层选项对象，参见[分析模块](../../docs/04-modules/01-overview.md)。
- 结果包含 `columns` 和 `rows`，保留列位置、重复行和空值。每次默认取 256 行，客户端汇总所有页。运行器会物化整份结果，单行请求含换行最多 4 MiB，整份结果最多 16 MiB。大批量导入可在同一写事务内分批传入 `UNWIND` 参数。
- 传入对象、数组、字符串、布尔值、`null`、有限数值和有符号 INT64 范围内的 `bigint`。超出安全整数范围的 `number` 会被拒绝。响应中的整数超出安全范围时返回 `bigint`，其余数字返回 `number`。将结果再次输出为 JSON 时须显式约定大整数编码，例如将 `bigint` 转为十进制字符串。

## 四、失败处理

对普通会话和按需会话，响应中每个 JSON 对象的字段名必须唯一。解开转义后同名也算重复。客户端拒绝带字节序标记的帧、非有限数和浮点溢出。收到此类响应会关闭会话。发送写事务提交或 `set` 后若回执无效，按提交状态未知处理。

`PavoError.stage` 保留引擎错误阶段。参数类型、范围与文件预检失败也可能抛出 JavaScript 原生异常。`timeoutMs` 默认 30000，按单次通信往返计算，分页涉及多次往返。超时或协议失步时终止进程并报告 `timeout` 或 `transport`。

普通事务的 `commit` 应答丢失或超时后，会话关闭。只读事务（含 `query` 和 `call` 自动开启的事务）的 `PavoError.commitUnknown` 为 `false`，无需核对写入。写事务的该标记为 `true`，须重开并按业务主键核实结果，再决定是否重试。普通运行器没有逐次提交状态字段，写事务在提交时收到 `storage` 错误也按结果不明处理。内核在写入前拒绝改动导入收据时，错误阶段为 `import`，标记为 `false`。

超时、响应编号错误和提交应答丢失用例通过 `rustc` 临时编译[故障测试程序](../acceptance/fixtures/fault_runner.rs)，Windows 与 Linux 使用同一流程。运行客户端本身无需编译器。

## 五、按需会话

在仓库根目录的 Bash 中，先按[独立命令行示例](../../docs/11-hosts/00-overview.md)用 `target/debug/pavo` 在临时目录创建含三行 `V` 的图。留在同一个终端，执行 `export PAVO_DEMO="$dir/demo.pavo"`。下列示例分别保存为仓库根目录的 `.mts` 文件，用 Node.js 运行。使用解压包时将导入路径改为 `./clients/typescript/` 下的同名文件，程序改为 `bin/pavo`。Windows 给程序名加 `.exe`。

在 Node.js 24+ 上打开已有索引的 v2 文件。请使用同一归档或同一源码提交的客户端和 `pavo`，`pavo --version` 只显示包版本。`timeoutMs` 默认 120000，每次请求独立计时。一次只允许一个请求，提前退出迭代时等待取消应答。

请先等请求完成并结束分页，再调用 `await db.close()`。空闲时客户端关闭输入，另给子进程完整的 `timeoutMs` 释放文件并退出。大图写入后的清理可能耗时数秒。超时会终止并回收进程，报告 `timeout`。非零退出码或信号退出报告 `transport`。这些关闭错误的 `commitUnknown` 为 `false`，已确认的写入无需重放。异常退出后若只读打开失败，请先以写模式重开恢复并核对数据。

关闭期间拒绝新请求，并发的 `close()` 共享同一次退出结果，结束后再次关闭无操作。请求或分页仍在进行时调用 `close()` 会直接终止进程，未拿到回执的 `set` 按提交结果不明处理。客户端因错误清理会话时保留原始错误。

`query` 收齐所有批次并核对结束帧后才返回。用 `pages` 逐批读取时，正常迭代结束前的行都是暂定结果。中途报错请丢弃已收批次。查询每页 1 至 4096 行，空集保留一批列头。`explain: true` 始终单批返回计划，计划行数可以超过指定页长。页长参数仍须为 1 至 4096。

分页必须保持列名和顺序，结束帧的版本须匹配所读快照。缺少首批、列变化、批次越界、版本不符或提前退出时未收到有效取消确认，客户端报 `transport` 并关闭会话。请求超时仍报 `timeout`。正常取消和明确的 `budget` 错误后可以继续查询。

写回执的变更数不得超过输入数，有实际变更时版本加一，无变化时版本保持不变。回执违反这些规则时按提交结果不明处理。

`DiskSession.set` 失败时检查 `PavoError.commitUnknown`。为真表示写入可能已落盘，客户端已关闭会话。请重开文件，按主键核对整批实际值，再决定是否重试。提交阶段出错、提交后刷新快照失败、超时或应答丢失都按此处理。旧版 [CLI](../../docs/11-hosts/03-disk-session.md) 的 `set` 存储错误缺少 `commitUnknown` 时也按结果不明处理。明确标记为 `false` 的提交前存储错误及参数或权限拒绝允许继续使用会话。

```ts
import { DiskSession } from "./tools/typescript/pavodb.ts";
const db = await DiskSession.open({cli: "target/debug/pavo", path: process.env.PAVO_DEMO!});
try {
  for await (const page of db.pages("MATCH (v:V) RETURN v.id", {}, {pageSize: 32})) {
    console.log(page.rows);
    break;
  }
} finally { await db.close(); }
```

默认只读。开启 `write: true` 后，利用 `pin` 和 `unpin` 在同一进程内核对 `set` 前后值。大整数传 `bigint`。[目录更新示例](disk_consumer.ts)与 [Python 对照](../python/check_disk_clients.py)共用相同数据与查询，包括缺参、权限、分页、第二页取消后再查、预算耗尽、执行计划、读键计数、语法树复用、快照和持久化重开。对照脚本另提供一份可丢弃的文件，由独立 Node 测试进程在解码前丢弃实际写回复。两行写入分别覆盖末键无效与整批提交，两种情况均须报告 `commitUnknown`，停用旧会话，再从重开结果判断实际状态。只在该进程串行测试期间临时替换一次回复处理，客户端库本身没有故障开关。

只比较已知键的前后值时，在同一独占写会话先读旧值、写一批、再读新值即可。若提交后还要查询旧版，使用 `withPinned`。下例会修改临时示例库。请用节点 1 分数仍为 10 的独立副本，预期输出版本 0、旧值 10 和新值 11。

```ts
import { DiskSession } from "./tools/typescript/pavodb.ts";
const query = "MATCH (v:V {id:$id}) RETURN v.score";
const db = await DiskSession.open({
  cli: "target/debug/pavo", path: process.env.PAVO_DEMO!, write: true
});
try {
  const old = await db.withPinned(async revision => {
    await db.set("V", "score", [{key: 1, value: 11}]);
    const {rows} = await db.query(query, {id: 1}, {pinned: true});
    return {revision, rows};
  });
  const current = await db.query(query, {id: 1});
  console.log(old.revision, old.rows, current.rows);
} finally { await db.close(); }
```

`withPinned` 等回调结束后释放快照并返回回调的结果。读取旧值要显式传 `pinned: true`。请等待操作完成、结束分页后再返回。已有固定快照时不能进入作用域，作用域内禁止嵌套或手动固定、释放。固定会延迟旧页复用，释放不保证立即缩小文件。每次 `set` 独立提交，回调失败不会撤销写入。若释放失败，会话关闭并保留回调原异常。没有原异常时报告释放错误。

对重复读取，可用 `statementCache: true` 启用[按需语句缓存](../../docs/11-hosts/03-disk-session.md)，默认关闭。CLI 在本次会话内按完整语句文本复用语法树。文本和字面量可能保留到淘汰或关闭，请将敏感值放入参数。每次按实际参数与快照重新绑定，查询、计划和执行统计共用缓存，结果仍逐次生成。开启后，`(await db.info()).statementCache` 提供条目数、计费字节、两项上限及累计命中、未命中、淘汰、跳过次数。字段类型见 [StatementCacheStats](disk.ts)。响应缺少必要统计、容量越界或计数回退时报告 `transport` 并关闭会话。

### 1、在同一次读取中收集统计

使用配套的 [CLI](../../docs/11-hosts/03-disk-session.md)。`profileOpen: true` 在 `info()` 中保留首次完整审计的 `openAudit`。`profile()` 只执行一次，除列和行外还返回快照修订和执行统计。默认只计数。`timing: true` 增加首行、末行、总耗时及消费耗时，单位为纳秒。消费时间包含在总耗时内。空集的首末行时间为 `null`。

```ts
import { DiskSession } from "./tools/typescript/pavodb.ts";
import { ProfileError } from "./tools/typescript/disk.ts";

const db = await DiskSession.open({
  cli: "target/debug/pavo", path: process.env.PAVO_DEMO!, profileOpen: true, statementCache: true,
});
try {
  console.log((await db.info()).openAudit);
  const point = "MATCH (v:V {id:$id}) RETURN v.id";
  console.log((await db.query(point, {id: 2})).rows); // [[2]]
  const result = await db.profile(point, {id: 1}, {timing: true});
  console.log((await db.info()).statementCache?.hits); // 1
  console.log(result.revision, result.rows, result.profile.operators); // 0, [[1]], 计划与实耗
  let count = 0;
  for await (const page of db.pages("MATCH (v:V) RETURN v.id", {}, {pageSize: 1, onProfile: console.log})) {
    if (++count === 2) break;
  }
} catch (e) {
  if (e instanceof ProfileError) console.log(e.profile);
  throw e;
} finally { await db.close(); }
```

分页时提供 `onProfile(report, revision)` 即开启统计。`pages` 或 `query` 启用 `timing: true` 时须同时提供 `onProfile`。逐页消费以及等待下一次迭代的时间计入 `consumerNs`。回调只接收已核对的终帧。正常完成时 `report.complete` 为真。提前取消或执行失败时为假，修订为 `null`，需要丢弃暂存行。带报告的执行错误是 `PavoError` 的子类 `ProfileError`。类型 `DiskProfile`、`ProfiledResult` 与 `OpenAudit` 见 [disk.ts](disk.ts)。缺少必要统计、完成行数或页数与实收不符、计时矛盾均按传输失败处理。统计与 `explain: true` 互斥。

## 六、多批导入只读预览

按[多批 CLI 示例](../../docs/11-hosts/00-overview.md#6在同一份快照上试算多批)准备已有库 `demo.pavo` 和输入文件 `series.json`。在仓库根目录运行以下 `.mts` 文件。Windows 的程序名加 `.exe`，也可设置 `PAVO_CLI` 后省略 `cli`。

```ts
import { previewImportSeries } from "./tools/typescript/pavodb.ts";
const report = await previewImportSeries("demo.pavo", "crm", "series.json", {
  cli: "target/debug/pavo", timeoutMs: 120_000,
});
console.log(report.position, report.projectedPosition); // 0, 2
for (const batch of report.batches) {
  console.log(batch.sequence, batch.status, batch.inserted, batch.rejections);
}
```

每次调用以 `pavo --import-series-preview` 完整只读打开现有数据库。输入文件最多 4 MiB，1 至 64 批，每批最多 4096 行，合计最多 65,536 行。客户端和 CLI 分别读取同一文件，调用期间请保持输入不变。预览不创建数据库、不改写文件、不推进收据。

`position` 是实际位置。只有 `ready` 推进 `projectedPosition`，供后批引用。`duplicate` 和 `rejected` 保持预计位置，拒绝后可在后批用同一序号修正。发生业务拒绝时仍返回包含全部批次的 `ImportSeriesPreview`。实际提交前须重新核对。超出安全整数范围的序号与位置用 `bigint` 表示。客户端还会检查报告中原始 JSON 数字的写法。序号、位置、计数和拒绝行号必须是整数。即使舍入后等于整数，带小数点或指数的报告字段也会被拒绝。整数 `-0` 与 Python 客户端一样按零处理。普通查询和输入属性仍可使用浮点数。

`maxGraphBytes` 和 `maxOpenRecords` 限制完整开库，`querySteps` 和 `queryBytes` 限制整组试算。请使用安全整数，后三项也接受 `bigint`。默认子进程超时为 120000 毫秒，报告上限为 16 MiB。超时、进程异常或报告不完整会抛出 `PavoError`，`commitUnknown` 始终为 `false`。参数或输入预检失败可能抛出原生异常。
