# 工作区配置

> **对应代码** — `rust-toolchain.toml`、`Cargo.toml` 与 `crates/pavodb/Cargo.toml`
> **维护提示** — 工具链、默认特性、依赖和发布策略改变时更新
> **最后验证** — 2026-12-19

## 一、版本和发布边界

Rust 工具链固定为 1.98.1，edition 2024，resolver 3。工作区成员继承 rust-version 1.98。当前只验证了 1.98.1。嵌入库默认启用 `analytics`，依赖设置 `default-features = false` 可仅保留查询与目录过程，`publish = false` 阻止意外发布。

工作区默认成员只有 `pavodb`。`pavodb-ffi` 和 `pavodb-server` 分别生成动态库与 HTTP 服务，单独构建时也可关闭默认特性。HTTP、Tokio 和令牌比较依赖只进入服务。Unix 存储打开标志使用 libc。参见[服务参数](../11-hosts/01-http.md)。

## 二、数据边界

运行构建或文档检查不会打开图数据库。命令行和运行器以 `:memory:` 表示内存图，SDK 使用 `Database::memory()`。文件名由调用者指定，示例使用 `.pavo`。当前写入 v2，v1 仅可读，未知版本拒绝打开。redb 缓存 16 MiB，v2 单值上限 8 MiB，逻辑值总计默认上限 256 MiB，64 位平台可显式配置至 4 GiB。只读按需访问可用 [RecordReader](../10-developer-api/00-overview.md)。存储细节见[持久化模块](../../prototypes/storage/README.md)。

默认预算为每条语句 200 万个工作单位和累计 128 MiB 的部分物化分配估算。通过 `Budget::new` 设置，不能视作总内存硬限制。开发配置 `debug = 0`，需要调试符号时设置 `CARGO_PROFILE_DEV_DEBUG=1`。浏览器默认关闭，仅显式运行[宿主脚本](../11-hosts/00-overview.md)时监听回环地址。
