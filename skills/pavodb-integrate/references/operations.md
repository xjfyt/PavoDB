# 数据与调试

## 文件生命周期

- 启动时显式决定内存库、新库或已存在的只读副本。`Database::open` 允许创建文件。只读优先 `Database::open_read_only`。需要恢复的文件在隔离副本上用匹配的原版处理。不要绕过锁或删除日志。
- PavoDB v1 升级使用 `pavo --copy SOURCE NEW_DIRECTORY`。目标目录必须不存在。成功后重开核对业务键、边数和抽样路径，再按用户授权切换。原件保留。
- Kuzu 和 Ladybug 使用 `tools/migration/README.md` 中的版本化逻辑导出与回导。原生文件不能直接作为 PavoDB 文件打开。

## 工具边界

在本机使用独立 `pavo-runner`。若缺 Python SDK，可按 `prototypes/runner/README.md` 使用逐行 JSON。只读文件打开附带 `"existing":true,"readOnly":true`，显式事务的 `begin` 也应传 `readOnly:true`。检查每条回复的 `id`、`ok`、`stage` 和 `more`。分页仍会先物化结果。

检查真实 AtlasGraph 源码是否包含 `docs/07-user-guide/06-pavodb.md`，按该文档选择本地模式。也可用本仓 `prototypes/hosts/viewer.py --ui viewer` 加载静态快照。两者都只用于可信本机。应用仍持有写锁时先在应用内 `Database::copy_to` 导出新目录。

把 `parse` 定位到单语句与 UTF-8 字节位置，`bind` 定位到字段、参数和变量作用域，`constraint` 核对主键及端点，`transaction` 核对事务所有权。预算不足优先缩小投影和遍历深度。`storage` 先确认格式和关闭状态。不要静默重试写入。缺参数时保持严格错误，只有明确需要验证原版对缺参表达式的处理时才使用会话选项 `set_missing_parameters_as_null(true)`，它可使整个赋值表达式变为 NULL。
