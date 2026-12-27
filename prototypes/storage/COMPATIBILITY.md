# 存储格式和写者兼容性

> **对应代码** — [固定记录](examples/compatibility/mod.rs) · [离线生成器](examples/compatibility_fixtures.rs) · [格式回归](tests/compatibility.rs) · [文件识别](src/disk.rs) · [CLI 格式矩阵](../../scripts/check_formats.py)
> **维护提示** — 更改头部、记录、版本标记、索引编码或 redb 时单独复核已支持的读取和回退路径
> **最后验证** — 2026-12-27

## 一、按版本选择写者

本表以 `abf7782` 的 PavoDB `0.1.0-preview.1` 为准，仅使用可信本地目录中的已关闭副本，假定目录及实体记录完整。格式版本由文件头确定。`pavo --version` 只显示包版本，早期同名预览版对无索引文件的处理见[实测记录](../../docs/08-progress/19-integrated-preview.md)。请保留原归档和完整提交号，使用配套的程序与客户端。

| 文件 | 当前整图读取 | 当前整图写者 | 按需磁盘会话与点写 | 旧写者和回退 |
|---|---|---|---|---|
| v1 完整快照 | 只读，JSON 上限 64 MiB。不能指定 `max_open_records` | 打开后仍只读，禁止提交。用 `--copy` 升级到新 v2 副本 | 拒绝打开与重建索引 | 原程序仅处理保留的 v1 副本。需要恢复时先在独立副本正常关闭 |
| v2 基础记录，无有效索引 | 支持 | 校验后可更改，首次实质提交建立索引 | `RecordReader` 可扫描。正常关闭且可只读打开时，点写拒绝并保留原件。磁盘会话要求先在独立副本上重建并验证索引 | 基础记录没有新约束时可按旧记录合同解读。只在原版本副本上回退 |
| v2 带主键和邻接索引 | 支持 | 可维护索引 | 要求索引完整。写模式还须满足[受限点写](TRANSACTIONS.md)条件 | 旧整图写者可能使索引失效，禁止在不同版本间交替写同一文件 |
| v2 带可选属性索引 | 支持 | 支持，维护可选索引 | 支持读取，点写禁止更改索引字段 | 旧写者可能丢失可选索引定义。切换前另存字段列表 |
| v2 含 `constraints-v1` 约束表 | 支持 | 按当前约束检查 | 只读会话要求索引有效。写模式拒绝整个目录 | 不支持该标记的读取器应拒绝。保留引入约束前的原库 |
| 未知头版本、错误 v2 标记或缺少载荷 | 拒绝 | 拒绝 | 拒绝 | 停止操作，保留原件，禁止修改版本号试写 |

`--copy` 创建当前格式的逻辑副本，检验源和副本的已提交图。可选属性索引是派生数据，另按[索引合同](INDEX.md)恢复，复核后再切换。当前写者通过识别旧数据进行验证。没有用历史发行二进制试写本轮新库，不承诺未来格式或旧程序能直接写回新副本。

## 二、复跑固定样本

从仓库根目录运行。示例只接受一个不存在的新目录，失败时保留已生成的部分供检查。Windows 可使用相同命令或显式加 `.exe`。

```bash
cargo test --locked -p pavodb-storage --test compatibility
cargo build --locked -p pavodb --bin pavo
cargo run --locked -p pavodb-storage --example compatibility_fixtures -- checks
target/debug/pavo --copy checks/v1.pavo checks/upgraded
target/debug/pavo --copy checks/v2.pavo checks/indexed
target/debug/pavo --indexes verify checks/upgraded/graph.pavo
target/debug/pavo --indexes verify checks/indexed/graph.pavo
```

对 `checks/unknown.pavo` 执行 `--copy` 应以非零状态退出，不创建目标。生成器直接向 redb 写入固定表名、键类型与 JSON 字节，再拼接固定头部。v1 与 v2 含相同的两个节点和一条有向关系。未知版本保留可解析的 v2 载荷，使缺失版本检查时能暴露误读。每次生成的 redb 页不要求逐字节一致。

回归检查带符号主键、INT64 最大值、非基本多文种平面字符、空值、关系方向和历史最大身份 7。独立拆解当前写者输出，逐字节比较目录、节点、关系、逻辑大小、索引版本标记及主键和双向邻接键。新旧编解码器同时漂移也应触发失败。固定记录用当前锁定的 redb 写入，不能代替跨 redb 版本的历史物理页样本。

## 三、用 CLI 复核格式和原件

用同一修订的可信程序和 Python 3.11 及以上运行。以下命令从仓库根目录执行。Windows 将 `python3` 换为 `python`，两个程序路径均加 `.exe`。

```bash
cargo build --locked -p pavodb --bin pavo
cargo build --locked -p pavodb-storage --example compatibility_fixtures
python3 -m unittest discover -s scripts -p test_check_formats.py
python3 scripts/check_formats.py --cli target/debug/pavo --fixtures target/debug/examples/compatibility_fixtures --report target/formats.json
```

脚本只操作新建临时目录中的合成库，每项用独立副本，结束后清理。可省略 `--report`。指定时需提供已有目录下的新文件名，全部通过后才写入 JSON。报告记录两份程序的 SHA-256 和每项预期拒绝原因、检查结果，不收录本机路径或子进程日志。失败时检查退出码及标准错误中的阶段、布局或调用名。

矩阵覆盖有索引 v2、无索引 v2、v1、未知版本、错误魔数、错误 v2 标记、缺少载荷七种布局。每种分别调用 14 个入口或参数组合，预期 98 项中成功 23 项、拒绝 75 项。所有拒绝和只读源文件共 90 项要求字节、大小、修改时间和文件身份均不变。逐项核对目录内容、返回值和错误消息，写入、重建及复制后另起进程核对节点、关系和索引。

无索引 v2 的两项写会话分别使用 `--write` 和 `--write --profile-open`。每项先核对拒绝后的原件和逻辑内容，再对同一临时副本执行 `--indexes rebuild`，按原参数重开写会话，将主键 `-4` 的 `score` 从 20 改成 21，最后重开验证。报告中的 `bytesSame`、`sizeSame`、`mtimeSame` 和 `identitySame` 比较初次命令前后，`rebuiltAndWrote` 单独记录后续复核，不增加矩阵项数。

这组检查针对正常关闭的固定样本。中断后需要恢复的文件以及已进入写后端才发现的实体或索引错误仍可能改变底层内容，详见[点写打开流程](TRANSACTIONS.md)。跨版本物理页、故障恢复和业务副本迁移需另行验证。

## 四、回退验证

切换前区分两种情况。

1. 尚未确认新写入时，关闭新库，核对原件摘要、图和权限，再切回保留的原版本副本。
2. 已确认新写入时，禁止直接切回旧状态。从保留的原件生成第三个工作副本，按留存顺序重放已确认的业务变更。示例检查下一身份是 8，并比对重开的全图和派生索引。若原版本无法表达新变更，或没有完整操作记录，停止切换，按[恢复演练](../../docs/05-maintenance/02-recovery.md)核实。

测试中的重放使用当前程序复建 v2 副本，不提供降级写入 v1 的工具。涉及进程断连、设备掉电与长期运行时，须另外记录故障时刻、旧新数据与外部确认边界。
