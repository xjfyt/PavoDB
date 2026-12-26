# SQLite

> **维护提示** — 修改校验深度或故障模拟方式时核对适用范围
> **最后验证** — 2026-12-26

## 一、开库检查

[SQLite PRAGMA 文档](https://www.sqlite.org/pragma.html#pragma_quick_check)的 `quick_check` 省去唯一性和索引与表数据的对应检查。该页随 SQLite 更新，本次只核对文档，未以某一 SQLite 版本跑速度对照。PavoDB 保留[完整索引审计](../../../prototypes/storage/INDEX.md)。选择较少的点查或顺扫时，仍需识别数量相同但身份、方向、主键或端点不同的输入。未引入快速跳过检查的模式。

## 二、中断模拟

[SQLite 测试说明](https://www.sqlite.org/testing.html#crash_testing)用替换虚拟文件系统来模拟中断。在 PavoDB 已有的[恢复演练](../../05-maintenance/02-recovery.md)中，进程退出、受限内存文件系统空间不足和虚拟机中断按故障位置分别验证。下一轮可补同一提交内多个写入位置的定点故障，尤其区分收到确认前后。没有移植 SQLite 的文件系统或日志实现，设备本身掉电仍待验证。
