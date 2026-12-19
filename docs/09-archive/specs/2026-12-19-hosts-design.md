# SDK、独立服务和 AtlasGraph 设计

> **DRAFT · 2026-12-19**　下列命令、端点和选项为设计目标。当前本机浏览器见[宿主现状](../../11-hosts/00-overview.md)。参考[AtlasGraph 调研](../../07-inspired/projects/atlasgraph.md)。

## 一、同一引擎的四种交付

嵌入库只负责本地数据。应用显式打开数据库。UI 和 SDK 都通过公开门面完成操作，不接触存储实现。

| 入口 | 打开数据库的一方 | 目标 |
|---|---|---|
| Rust 库与语言绑定 | 宿主进程 | 无 HTTP、Node.js、GUI 或自动监听 |
| CLI | 本地命令或已启动服务，二选一 | shell、批处理、迁移与检查。机器输出与诊断分流 |
| AtlasGraph 桌面 | 本地驱动或通过 HTTP 远程连接 | 允许只读连接，文件被占用时提示改用已运行的服务 |
| Server 与 Docker | 唯一服务进程 | 同一数据卷只交给一个进程，浏览器和客户端通过 API 访问 |

首批 SDK 以 Rust 为准，随后验证 Python、Node.js 与 C。参数绑定支持标准类型，校验类型映射、取消、错误翻译与批量迭代。C 句柄必须明确创建与释放配对、线程规则、字符串寿命、Arrow 释放和 panic 边界。Node 大整数保持精度，Python 日期和嵌套值不靠字符串猜类型。后续 Bolt 兼容性独立评估。

## 二、可选界面与部署

拟提供 `slim` 与 `full` 两种镜像。前者只有服务和 CLI，后者增加经版本校验的 AtlasGraph 静态产物。两者共用同一数据格式。构建期生成静态文件，运行时 Rust 同源托管，不在线下载 UI。现有 AtlasGraph 的 Node + Neo4j 部署可独立保留。

| 拟议选项 | 能力 | 拒绝条件 |
|---|---|---|
| `--ui off` 默认 | 核心 API 按服务配置独立运行 | 静态资源和 UI 专用端点均不可访问 |
| `--ui viewer` | 授权范围内预置模板浏览 | 任意文本查询、写操作、路径和扩展请求均拒绝 |
| `--ui studio` | 经过认证的参数化查询、计划、导出及按权限编辑 | 无身份或缺少对应权限时服务端拒绝 |

slim 请求开启 UI 时启动失败并给出明确信息。viewer 对应身份也不得绕过界面直接调用通用写 API。部署默认只向主机回环发布端口。远程部署单独配置 TLS、认证、来源校验、速率限制和审计脱敏。禁用默认管理员密码，文件导入导出限定到批准目录。启动读就绪状态须等待恢复完成。停机停止接单并等待提交结算，失败时保持卷可恢复。

## 三、先接浏览，再接编辑

适配器按 [AtlasGraph 数据入口](https://github.com/xjfyt/AtlasGraph/blob/692aca3/src/utils/database.ts)输出浏览结果。现有网页在启动、标题、查询和 ID 分支中有 Neo4j 假设，需在 AtlasGraph 独立版本引入能力发现。PavoDB 仓只维护服务适配、接口样本与客户端合同测试。

| 端点草案 | 输入和返回边界 |
|---|---|
| GET /api/config | mode、database，追加 engine、dialect、apiVersion、capabilities。禁止返回文件路径与凭据 |
| POST /api/connect_db | 验证身份和数据集，只报告 read_only 与 auto_created 等必要状态。网络请求不可传任意本地路径 |
| POST /api/get_schema_stats | 返回 total_nodes、total_edges、labels、rel_types，区分真实计数、采样和截断 |
| POST /api/execute_cypher | viewer 仅支持 nodes、relationships、neighbors、search、stats 模板。studio 单独绑定 query 和 params，并验证读写分类 |

保留 Graph、Table、RAW。`nodes` 与 `edges` 只承载可见子图，`columns` 与 `rows` 保留真实列序和重复行。节点和关系使用不同命名空间的稳定字符串 ID。每条边都返回 id、source、target、label、properties，不用端点拼接替代。结果按完整行裁切，同时设置 truncated。整型越界和嵌套值走类型化编码。

后续追加有作用域、可失效的分页游标。先以每页 25 个样本、每次展开 50 条边试验，另限总字节、深度与时间。邻居增量布局保留已有节点位置，超级节点可按方向和关系筛选。最短路径、查询计划和证据面板按能力开启，UI 不推断用户权限。

## 四、接入验收

1. 合成团队图由 PavoDB 服务真实返回。桌面和手机宽度都要验证 9 点 12 边、标签筛选、详情、搜索、分享恢复、反向边和分页。未知引擎不可显示成 Neo4j。
2. 验证 off 没有 UI 资源，viewer 直接发写请求失败，studio 无授权时失败。导出与浏览权限分开。模拟服务通过与真实引擎通过分别记账。
3. 只更新选定的平行边，写冲突回读权威值。断开后旧请求不得覆盖新库。容器在相同卷上串行重启和切换模式，验证只读卷、锁、资源缺失及版本不匹配。
