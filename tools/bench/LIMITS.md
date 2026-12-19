# 工作进程硬上限

在 64 位 Windows 或 Linux 上用独立 Python 进程启动 [limit_worker.py](limit_worker.py)。第一项是每个进程的 MiB 上限，接着指定驱动名和驱动参数，包装器在启动任何工作进程前设置并读取系统限额。设置失败则退出。只用于可丢弃的合成数据。

```bash
python tools/bench/limit_worker.py 1024 property_indexes --cli target/release/pavo --baseline "$old/pavo" --report "$work/props.json"
```

对 `workload` 驱动也适用，包装器自动填写该驱动的 `--external-limit-bytes` 和 `--limit-context`。按阶段使用不同限制时使用单独报告。不要把系统上限、工作集峰值和单查询预算混合。

- Windows 使用独立的 Job Object，限制每个进程的已提交内存，峰值工作集来自 GetProcessMemoryInfo。读写量来自 GetProcessIoCounters。
- Linux 使用 RLIMIT_AS 限制每进程虚拟地址空间，峰值驻留内存来自 wait4。优先读取子进程的 /proc/PID/io。已退出进程禁止读取时，用单线程父进程 wait4 前后 /proc/self/io 的累积差，扣除第一次读计数文件自身的字节数。该差值要求驱动独占回收过程，不可在多个线程并发复用。无法取数时保留缺项。
- 进程传输量包含程序装载、文件、标准输入输出等，不能视为物理设备读写。Linux 的存储层读写另列。系统限额语义不同，跨系统比较时分别记录。非零退出、超时、内存耗尽和查询返回资源错误均保留在分母。
