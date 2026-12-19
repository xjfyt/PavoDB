# 本地图谱浏览器

> **维护提示** — JSONL 协议、模板、数据限制或 HTTP 路由变更时同步更新
> **最后验证** — 2026-12-20

## 一、启动

使用 Python 3.9+ 和路线 B 的运行器，传入已关闭的 PavoDB 小图文件。终端输出本机访问地址。端口默认随机分配，Ctrl+C 停止。只有显式指定 `--ui viewer` 才加载数据和开放界面。

```bash
cargo build --locked -p pavodb-runner
python3 prototypes/hosts/viewer.py --ui viewer --runner target/debug/pavo-runner --database sample.pavo
python3 prototypes/hosts/test_viewer.py --runner target/debug/pavo-runner
python3 prototypes/hosts/test_viewer_transport.py
```

测试命令用临时文件创建独立的 9 点 12 边图，含平行边、自环和反向边。可在命令末尾加 `C37` 单独复查邻居。C36–40 走真实运行器与 HTTP，浏览器交互见第三节，未覆盖 AtlasGraph 原客户端。

## 二、数据与权限边界

浏览器构造快照时通过[运行器](../runner/README.md)指定 `readOnly` 与 `ordinaryOnly`，在读取节点和关系前拒绝包含知识账本专用表的文件。未支持该标志的运行器会拒绝打开。普通图仍须由宿主预先确保当前使用者可以查看全部内容。

`viewer.py` 一次性只读打开已有文件，在只读事务中查询目录、节点和有向关系，回滚、关闭并等待子进程退出，之后才提供 HTTP 内存快照。文件打开遵循底层运行器的锁规则，若需恢复则拒绝加载。仅在可信的单人开发机使用离线副本。数据更新后需要重启刷新。本服务仅监听 127.0.0.1，检查 Host 和 Origin，无账号认证，同机进程均可访问。不可代理到公网。

- 默认 `off` 仅提供 `GET /health`，不启动数据库进程。
- `viewer` 增加本地静态资源与 `GET /api/config`。用 JSON 对象 `{}` 调用 `POST /api/connect_db` 和 `POST /api/get_schema_stats`。
- `POST /api/execute_cypher` 只接收 `{"request":{"template":"nodes","label":"Person"}}` 这类模板。支持 nodes 可选 label、relationships 可选 type、neighbors 必填 ids 数组、search 必填 text 和 stats。拒绝路径、任意 Cypher 和额外字段。搜索属性为 name、code、id。
- 沿用 AtlasGraph 的节点、边、列、行及 truncated 结构。内部身份分别加 `n:` 和 `r:` 前缀。超出 JS 安全整数的属性用 `{"$int64":"…"}`。原 AtlasGraph Web 的引擎识别逻辑仍需单独适配。
- 上限为 2000 节点、4000 边、运行器单行 8 MiB、启动查询 30 秒。超限拒绝启动。查询返回前 25 个节点或 50 条关系，表格和 JSON 显示最近一次结果。点击节点展开时合并画布，初始关系图不展示孤点。HTTP 请求体上限 8 KiB，结果超过 2 MiB 拒绝返回。POST 只接受唯一、有效的 `Content-Length`，不接受分块传输。界面关闭或拒绝访问时，先返回 404 或 403，再丢弃长度明确且未超限的请求体，避免 Windows 在对端读取响应前复位连接。

## 三、交互复核

在本地隔离环境安装 Playwright 与其 Chromium，可用下列命令生成临时示例文件，在 1360 和 390 像素宽度检查搜索、选择、邻居展开、表格、JSON 和全图复位。已安装浏览器时也可传 `--chromium` 和可执行文件路径。

```bash
cargo build --locked -p pavodb -p pavodb-runner
python3 prototypes/hosts/browser_smoke.py
```

在桌面和窄屏打开终端输出的地址，检查类型计数、搜索、拖动、点选、邻居展开、关系方向和表格中的平行边身份。关闭服务再用默认模式启动，应仅健康检查可用。当前没有 Studio 写入、在线更新、分页游标或容器部署能力。
