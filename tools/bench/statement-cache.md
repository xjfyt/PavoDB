# 固定快照下的语句缓存对照

> **对应代码** — [Rust 探针](../../crates/pavodb/examples/statement_cache.rs) · [限额与报告](statement_cache.py) · [报告回归](test_statement_cache.py)
> **维护提示** — 调整缓存策略、查询模板、采样次数或校验规则时同步更新报告格式与预期
> **最后验证** — 2026-12-27

## 一、复现

使用 64 位 Windows 或 Linux、Python 3.9 以上及同一修订的 release 程序。只读访问已关闭的 [K0 合成图](workload.md)。已有工作目录可略去准备步骤，按实际数据填写 `--scale` 和 `--distribution`。小图和中图需要 `workload-input.json`，大图需要 `workload-rebuilt.json`。每次指定新的报告文件。

```bash
cargo build --release --locked -p pavodb --example workload --example statement_cache
python3 tools/bench/workload.py --stage prepare --workspace cache-k0 --scale small --distribution long-tail --report cache-input.json
python3 tools/bench/statement_cache.py --workspace cache-k0 --scale small --distribution long-tail --report cache-run.json
python3 -m unittest discover -s tools/bench -p test_statement_cache.py
```

驱动用[进程限额](LIMITS.md)施加 128 MiB 上限，记录程序和输入文件运行前后的 SHA-256、进程峰值驻留内存、CPU 和传输量。使用 `--worker` 指定其他位置的配套程序。源码归档缺少 Git 元数据时用 `--revision` 填写已核对的提交。仅排查问题时可直接运行 `statement_cache FILE SCALE DISTRIBUTION`，该方式缺少限额、文件摘要和独立报告校验。

## 二、采样口径

同一进程只打开一次 [RecordReader](../../crates/pavodb/DISK_QUERY.md) 并审计全部索引。每组固定六对，交替按关闭、开启和开启、关闭的顺序执行。每段开始时语句缓存为空，保留同一快照，不清理文件系统缓存。每段 288 次主键查询，分为首条 `firstNs`、另 31 条 `fillNs` 和后续 256 条 `steadyNs`。稳定阶段指采样位置，连续未命中的场景也保留。计时范围只包住 `SnapshotQuery::execute`，不含输入生成、结果校验和报告编码。首次耗时不代表冷开库。

按 2、节点数加一、1、节点数的一半、节点数、101、102 循环换键，覆盖空结果和孤立节点。只改返回列别名的固定三位后缀以控制语句文本数量。常规上限为 16 项和 1 MiB。下表按每段开启缓存时的全部 288 次计算，分开记录语句命中与图中是否存在该主键。

| 场景 | 文本数 | 命中 | 未命中 | 淘汰 | 跳过 |
|---|---:|---:|---:|---:|---:|
| `single` | 1 | 287 | 1 | 0 | 0 |
| `rotate8` | 8 | 280 | 8 | 0 | 0 |
| `rotate32` | 32 | 0 | 288 | 272 | 0 |
| `unique` | 288 | 0 | 288 | 272 | 0 |
| `byteLimit` | 1，限 1 字节 | 0 | 288 | 0 | 288 |

每组每种模式的 `summary.cases` 分别汇总 6 条首读和 1,536 条稳定读，保留每对稳定读的结果。p50 和 p95 取升序排列后向上取整的对应秩，另列最大值。`fasterPairs` 只计算开启后的稳定读 p50 严格降低的对数。延迟无通过阈值。整场进程峰值不能分摊成各模式的内存占用。

## 三、独立校验与分段

每次核对完整列名、顺序和结果值。另将每组 288 个输入分别重放到两种模式，逐次核对步骤和字节。补测 INT64 两端及超上界、空值、缺参、类型错误和额外参数，再按[生成规则](workload_graph.rs)核对包含平行边、自环和随机端点的前 104 行一跳结果。

每段冻结缓存统计后，验证刚好够用的额度。再分别于首批回调取消、少一步、少一字节时核对错误阶段和已扣费用。每次失败后立即以新预算执行同一查询，单列首条恢复耗时 `reusedNs`，接着再执行同一请求 32 次。每组每种模式按失败原因分别汇总 6 条首读和 192 条后续读 `warmNs`。计费和恢复检查不进入主样本。

主样本的每段 256 次稳定读、恢复后的每段 32 次后续读都必须能测出正的 p50。允许少量过短的计时间隔取整到零。诊断阶段和单次首读不参与配对排名。

`diagnosticNs` 来自独立的 256 次无缓存点查，依次记录词法与解析合计、绑定、编译及访问选择、主键查找和记录解码、投影、内存回调交付。投影时间已扣除回调时间。诊断另读时钟，未模拟管道确认和下游等待，不能把各段分位数相加当作请求耗时。运行异常、分母缺失、顺序或计数不符均应保留失败报告。
