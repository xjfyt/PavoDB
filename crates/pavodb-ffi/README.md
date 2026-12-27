# PavoDB C 接口 v1

> **对应代码** — [C 头文件](include/pavodb.h) · [实现](src/lib.rs) · [C11 示例](tests/embed.c) · [Python ctypes 示例](tests/smoke.py)
> **维护提示** — 变更导出符号、布局、所有权、事务或 JSON 合同时同步维护本页和两个客户端。破坏二进制兼容性的更改需新建版本。
> **最后验证** — 2026-12-27（运行验证另见[实施台账](../../docs/08-progress/01-status.md)）

## 一、构建与接入

在宿主进程内直接加载 PavoDB。此接口面向开发预览版，不承诺 Kuzu 或 Ladybug 的二进制接口和磁盘格式兼容。

从仓库根目录构建。默认启用分析过程，按需追加 `--no-default-features` 可裁掉 `analytics`。macOS 输出 `libpavodb_ffi.dylib`，Linux 输出 `libpavodb_ffi.so`。Windows MSVC 输出 `pavodb_ffi.dll` 和链接时使用的 `pavodb_ffi.dll.lib`。验证使用独立临时目录。保持 Python 3.9+、C11 编译器和 Rust 动态库的目标架构一致。下面的路径假定使用原生目标和默认 Cargo 输出目录。切换到 Release 时构建追加 `--release`，并将两处 `target/debug` 替换为 `target/release`。

macOS 需要 `cc`、`nm`、`otool`，Linux 需要 `cc` 和 GNU `nm`。可以通过 `CC` 指定编译器可执行文件。

```bash
cargo build --locked -p pavodb-ffi
python3 crates/pavodb-ffi/tests/smoke.py target/debug
python3 crates/pavodb-ffi/tests/coexist.py target/debug
python3 -m unittest discover -s crates/pavodb-ffi/tests
```

Windows 在匹配架构的 Visual Studio 开发者 PowerShell 内执行，需要支持 `/std:c11` 的 `cl.exe`、Windows SDK、`dumpbin.exe` 与 Rust MSVC 工具链。使用 `/TC` 编译 C11 客户端时，把导入库放在 `/link` 后面，避免编译器按 C 源文件读取库。此清单未覆盖 MinGW。

```powershell
cargo build --locked -p pavodb-ffi
python crates/pavodb-ffi/tests/smoke.py target/debug
python crates/pavodb-ffi/tests/coexist.py target/debug
python -m unittest discover -s crates/pavodb-ffi/tests
```

C 客户端包含 `pavodb.h`。macOS 和 Linux 链接 `-lpavodb_ffi`。Windows 链接导入库 `pavodb_ffi.dll.lib`，将配套 DLL 放到宿主可执行文件同一目录。动态绑定使用 C 调用约定，加载后先确认 `pavodb_v1_version() == 1`。下文省略符号前缀 `pavodb_v1_`。

macOS 安装名为 `@rpath/libpavodb_ffi.dylib`。宿主应指定实际分发位置，例如库和可执行文件同目录时使用 `-Wl,-rpath,@loader_path`。Linux 下同目录分发可使用 `-Wl,-rpath,'$ORIGIN'`。直接通过 ctypes 加载时传入库的绝对路径。升级旧二进制时请重新链接曾经写入构建路径的宿主。

[共存检查](tests/coexist.py)使用 `nm` 或 MSVC `dumpbin /EXPORTS` 对照头文件的 12 个函数，要求无缺失且无额外导出。编译后只把运行库复制到临时可执行文件旁，运行 C 客户端并核验 INT64 上限。[脚本单测](tests/test_native.py)使用模拟数据检查编译命令与导出解析，不代表相应平台的动态库已实机通过。macOS 还检查安装名。安装参考引擎后追加 `--wheels`，分别按两种顺序加载 PavoDB 和一个参考引擎并交错读写。`--triple` 是额外诊断，先检查两个参考引擎能否单独共存。当前 macOS 固定版本在此步出现类型注册冲突。迁移工具应隔离参考进程，不能共享数据文件。详见[兼容边界](../../docs/07-inspired/projects/ladybug.md)。

## 二、打开数据库与执行

| `open` 模式 | 路径 | 行为 |
| --- | --- | --- |
| `PAVODB_V1_MEMORY` | `NULL, 0` | 新建独立内存库 |
| `PAVODB_V1_READ_ONLY` | 已有文件 | 只读打开已关闭且一致的库，不创建或修复 |
| `PAVODB_V1_READ_WRITE` | 文件路径 | 打开或创建，拒绝未知文件格式 |
| `PAVODB_V1_CREATE_NEW` | 新文件路径 | 排他创建 v2 文件。路径已存在时返回错误，不覆盖原库 |
| `PAVODB_V1_OPEN_EXISTING` | 已有文件 | 独占打开已有库。路径缺失时返回错误，不会创建新文件 |

内存库必须显式选择 `PAVODB_V1_MEMORY`。磁盘模式下路径参数按文件名处理，不识别 CLI 的 `:memory:` 别名。旧版 v1 格式始终只读，显式只读访问优先使用 `PAVODB_V1_READ_ONLY`。较早的 v1 动态库只接受模式 0 至 2。使用新模式前请配套部署新版动态库，遇到不支持的模式切勿自动改用打开或创建。

对同一数据库句柄调用 `session(db)` 创建独立会话。每个会话串行执行，重叠调用会返回 `session busy`，并行读取请分配不同会话。

- 输入为 UTF-8 地址和字节数，长度不含 C 结束符。路径上限 64 KiB，语句 1 MiB，参数 4 MiB。只有长度为零时可传空指针。调用者保证输入连续、可读且在调用期间不变。
- `query` 和 `prepare` 每次只接受一条 Cypher，可带末尾分号。额外语句会使整条输入在执行前返回 `parse` 错误。需要多条原子写入时先 `begin(session, 0)`，逐条调用并检查返回值，全部成功后再 `commit`。
- `query` 接收语句和 JSON 对象，例如 `RETURN $n AS n` 与 `{"n":42}`。空参数等同 `{}`。对象及嵌套对象中的字段名在解开转义后必须唯一，重复时返回 `ffi` 错误。[原始 JSON 整数](../../docs/10-developer-api/00-overview.md)超界属于参数解析错误，阶段为 `ffi`。重复语句可用 `prepare` 保存语法树，再用 `run` 传入不同参数。计划可跨会话复用，每次按当前快照重新绑定。
- 事务外可直接读。`begin(session, 1)` 固定只读快照。写操作必须先 `begin(session, 0)`，第二个写事务立即失败。使用 `commit` 提交或 `rollback` 放弃。
- 显式事务中，`query` 或 `run` 取得会话后失败，包括参数解析失败或结果编码超过 16 MiB，会立即丢弃私有变更并释放写者。原会话仍须调用 `rollback` 后才能继续执行。单独的 `prepare` 失败不会中止事务。
- 另一线程可调用 `cancel(session)` 请求协作取消当前执行。它不会中断语法解析、结果复制或提交，也不会预先取消下一个请求。请求已发出不保证执行被打断。

## 三、返回值与资源释放

`pavodb_v1_reply` 按值返回，依次为 `uint32_t status`、固定为零的 `uint32_t reserved` 和 `uint64_t handle`。保留完整 64 位精度。

| `status` | `handle` |
| --- | --- |
| `PAVODB_V1_OK` | 打开库、创建会话或准备语句返回对应句柄。查询返回结果文档。事务操作和取消返回零。 |
| `PAVODB_V1_ERROR` | 错误文档，例如 `{"stage":"ffi","error":"invalid handle"}`。引擎错误保留原阶段。 |
| `PAVODB_V1_INTERNAL` | 零。发生内部故障，丢弃故障会话。提交结果不确定时先核实数据，避免自动重试写入。 |

查询结果形如 `{"columns":["n"],"rows":[[42]]}`。结果整批编码，上限 16 MiB，不含末尾空字节。该上限不限制执行过程的全部内存。大结果应限制投影与行数。

1. 对结果或错误调用 `n = copy_json(handle, NULL, 0)`。返回值包含末尾空字节，零表示不可读取。
2. 宿主分配独占可写的 `n` 字节，调用 `copy_json(handle, dst, n)` 并检查返回值等于 `n`。容量不足时返回所需大小且不写入。解析前 `n - 1` 字节，缓冲区由宿主自行释放。
3. **每个非零句柄都要调用一次 `release`，包括错误文档和无需读取的结果。** 文档独立于会话。会话保留数据库引用，销毁会话会回滚未提交写入。

句柄仅在当前动态库实例内有效，不能跨进程或卸载后复用。不要并发释放正在使用的句柄。数字句柄可检测失效或类型不符，无法验证宿主提供的地址。Rust 的展开式 panic 在接口边界捕获，非法指针、进程中止和内存耗尽不在保障范围内。
