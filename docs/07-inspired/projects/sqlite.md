# SQLite

> **维护提示** — 修改校验深度或故障模拟方式时核对适用范围
> **最后验证** — 2026-12-27

## 一、开库检查

[SQLite PRAGMA 文档](https://www.sqlite.org/pragma.html#pragma_quick_check)的 `quick_check` 省去唯一性和索引与表数据的对应检查。该页随 SQLite 更新，本次只核对文档，未以某一 SQLite 版本跑速度对照。PavoDB 保留[完整索引审计](../../../prototypes/storage/INDEX.md)。选择较少的点查或顺扫时，仍需识别数量相同但身份、方向、主键或端点不同的输入。未引入快速跳过检查的模式。

## 二、中断模拟

[SQLite 测试说明](https://www.sqlite.org/testing.html#crash_testing)用替换虚拟文件系统来模拟中断。在 PavoDB 已有的[恢复演练](../../05-maintenance/02-recovery.md)中，进程退出、受限内存文件系统空间不足和虚拟机中断按故障位置分别验证。连续演练在确认写之后中断仍有待续页的进程，还可单独发送一批两行更新后中断且不读回执。前者必须保留确认值，后者允许整批新值或整批旧值。按[报告复核实现](../../../tools/bench/verify_soak.py)逐轮检查状态与累计次数。没有移植 SQLite 的文件系统或日志实现，设备本身掉电仍待验证。

2026-12-27 复核 [SQLite 测试说明第 3.2 节](https://www.sqlite.org/testing.html)。借用逐一移动 I/O 失败位置、分别测试一次失败和持续失败的思路。PavoDB 在 [redb 测试后端](../../../prototypes/storage/src/tests/point_io.rs)另加先转发、完成后再报错一组，用来观察写入方没有拿到成功结果时的状态。覆盖双行更新与写者关闭，逐份换回普通后端重开、检查索引并再次写入。未对 SQLite 程序做差分或计时。

## 三、计数与扫描

2026-12-26 对照 SQLite 的[语句计数接口](https://www.sqlite.org/c3ref/stmt_status.html)和[扫描统计接口](https://www.sqlite.org/c3ref/stmt_scanstatus.html)。前者给出指定事件的计数并允许复位，后者可逐项查看执行信息。这里只比较公开文档，未测试特定 SQLite 构建。PavoDB 的[查询统计](../../../crates/pavodb/DISK_QUERY.md)按一次调用给出实耗，中断时标记不完整，只在含义相同的执行器上对照估计和实际读取量。没有新增跨调用累加器。已按[实验计划](../../09-archive/plans/2026-12-26-next-experiments.md)分别试验原子和局部计数，默认实现保持原样。
