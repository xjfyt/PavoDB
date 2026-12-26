# 本地知识账本

> **维护提示** — 变更请求和授权合同后复核示例、备份与负例
> **最后验证** — 2026-12-26

在仓库根目录运行 `cargo build -p pavodb-knowledge --locked --release`。将**一个** UTF-8 JSON 对象送入 `target/release/pavo-knowledge` 的标准输入，Windows 加 `.exe`。成功时退出 0 并返回 `{"ok":true,"result":...}`。错误退出非零，返回 `ok=false`、`stage`、`message`。命令行不接收其他参数。请求最多 8 MiB，每个进程共用一次默认计算预算。

本工具面向可信的本机数据所有者，允许选择文件、身份、授权与变更流。禁止直接向其他用户转发请求。普通读者通过应用提供的已鉴权查询使用指定视图。详情见[账本](../../docs/04-modules/08-knowledge-journal.md)和[交换](../../docs/04-modules/09-rdf-skos.md)。

## 一、用法

下列每行单独发送，示例使用相对路径。新建命令不会覆盖旧文件。时间单位为 UTC Unix 微秒。

```jsonl
{"op":"create","path":"book.pavo","stream":"example-1"}
{"op":"import","path":"book.pavo","id":"load-1","recordedAt":1,"origin":{"dataset":"demo","system":"editor","document":"a"},"revision":1,"format":"ttl","text":"<urn:book> <urn:name> \"书\"@zh .","access":{"origin":{"dataset":"demo","system":"editor","document":"a"},"revision":1,"audience":"public"}}
{"op":"evidence","path":"book.pavo","view":{"principal":"reader","knownAt":1,"validAt":1}}
{"op":"export","path":"book.pavo","view":{"principal":"reader","knownAt":1,"validAt":1},"format":"nq"}
```

## 二、请求字段

所有操作使用 `op`，下表除 `parse` 和 `validate` 外需要 `path`。请求模型见[命令入口](src/bin/pavo-knowledge.rs)和[数据类型](src/model.rs)。未识别字段会被拒绝。超出[原始 JSON 整数范围](../../docs/10-developer-api/00-overview.md)的请求返回 `request`，不会打开或修改账本。

| 操作 | 其他输入和结果 |
|---|---|
| `validate` | 独立 Turtle 字符串 `shapes` 和 `data`，可选 `shapeBase`、`dataBase`。布尔值 `complexPaths` 默认为 `false`，仅在此操作可启用复合路径。查看[形状校验](../../docs/04-modules/11-validation.md)的 `conforms` 与逐项报告 |
| `parse` | `format`、`text`、可选 `base`。离线校验并返回 N-Quads 和唯一陈述数 |
| `create`、`head` | 新建指定 `stream`，或只读核对 `start` 与 `head` 游标 |
| `import` | 如上。整份修订导入，不传授权时沿用已有策略，新源默认私有 |
| `preview`、`append` | `batch` 包含身份、修订、授权或形状策略。前者只读预览，后者重新校验后提交。撤回须在修订上显式传 `body:null` |
| `changes`、`replay` | 指定已消费游标 `after` 和 `limit` 返回一页完整事件。目标库逐个提交 `change` |
| `backup` | `directory` 为备份目录，返回一致副本路径 |
| `evidence`、`vocabulary` | 指定 `view`。词表另可传单个 `graph` 词项，缺省读默认图 |
| `infer` | 指定 `view` 和 `rules`，如 `{"version":1,"enabled":["subClass","subProperty","domain","range"]}`。返回带来源的[证明图](../../docs/04-modules/10-inference.md) |
| `catchUp` | `path` 为已有副本，`source` 为可信源库，`limit` 为本次最多同步的事件数 |
| `index` | `view`、`rules`、新建的 `directory`。返回[覆盖版本](../../docs/04-modules/12-knowledge-search.md) |
| `search` | `view` 和 `request`，如 `{"query":"中文","topK":5}`。精确扫描时不传 `directory` 和 `rules`，使用索引时两者都要传。可用 `required` 要求精确匹配源库检查点 |
| `communities` | `view`、`rules`、可选 `required`，返回覆盖版本和社区成员 |
| `export` | 先按 `view`、`format` 返回投影报告，接受损失后增加 `acceptProjection:true` 获取文本 |

若在接收答复时中断，先检查游标。用相同批号和内容重试可核实已提交的事件。若查询预算不足，缩短变更页或使用 Rust API 选择预算。
