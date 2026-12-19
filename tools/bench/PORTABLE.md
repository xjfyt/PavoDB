# 跨平台验证关闭后的 v2 合成副本

> **对应代码** — [副本检查](portable.py) · [输入和结果校验回归](test_portable.py) · [跨系统交接](../../docs/06-build/02-platform-validation.md)
> **维护提示** — 更改 v2 记录、索引、CLI 参数或磁盘执行计划时，同步检查两端夹具与断言
> **最后验证** — 2026-12-20

## 一、范围和准备

用相同提交分别构建两个系统的 `pavo`。在各自的本地卷上创建独立的空目录，仅交换脚本生成且已经关闭的合成数据库。脚本不传输文件，不打开网络连接。各步核对退出码并保存标准输出的单行 JSON，登记系统、卷类型、提交和两个 `cliSha256`。各系统编译产物可有不同摘要。

```bash
git rev-parse HEAD
git status --short
cargo build --locked --release -p pavodb --bin pavo
python3 -m unittest discover -s tools/bench -p test_portable.py
```

Windows 使用 `python -X utf8` 和 `target/release/pavo.exe`。脚本只需 Python 3.9+ 标准库。若自定义构建目录，指定相应 `--cli`。下文以 `exchange` 为本轮新目录，假定每条命令均从仓库根目录执行。全程只在专用目录内操作，不让其他进程同时修改、替换或同步文件。

## 二、Windows 生成，Linux 复核并回传

在 Windows 上生成一份夹具，等待命令退出 0。记录 `sha256`，再按二进制原样复制 `win.pavo` 到 Linux 本轮空目录。文件摘要由源端提供，不能用收到的文件自行计算后填回。

```powershell
python -X utf8 tools/bench/portable.py create --cli target/release/pavo.exe --file exchange/win.pavo
```

Linux 先核验原件。将 `SOURCE_SHA` 替换为上一步的 64 位十六进制摘要。成功后在指定的新文件内写入回执，核对 `sourceSha256` 与原件相同，`sha256` 为新文件摘要。

```bash
python3 tools/bench/portable.py verify --cli target/release/pavo --file exchange/win.pavo --sha256 SOURCE_SHA
python3 tools/bench/portable.py mark --cli target/release/pavo --file exchange/win.pavo --sha256 SOURCE_SHA --output exchange/linux-reply.pavo --marker linux-verified
```

仅将关闭后的 `linux-reply.pavo` 复制回 Windows 的新路径。用 Linux 返回的 `sha256` 替换 `REPLY_SHA`，回执标签保持一致。在 Windows 同时复核最初的原件。

```powershell
python -X utf8 tools/bench/portable.py verify --cli target/release/pavo.exe --file exchange/linux-reply.pavo --sha256 REPLY_SHA --marker linux-verified
python -X utf8 tools/bench/portable.py verify --cli target/release/pavo.exe --file exchange/win.pavo --sha256 SOURCE_SHA
```

另起新目录，交换两端角色再执行一次。Linux 用 `create` 建库，Windows 用 `verify` 和 `mark`，Linux 用 `verify` 复核带 `--marker` 的回执及不带该参数的原件。两组结果各自记录。只在一个系统内走通流程只能验证该机上的工具行为。

## 三、成功和失败判据

- `create` 排他新建并整批写入 UTF-8 主键、带换行的文本、组合字符、布尔值和超过 2⁵³ 的有符号整数。3 个节点含一个孤点，4 条带属性的关系含两条平行边、一条自环和一条反向边。关闭后显式建立 `V.title` 和 `V.score` 等值索引并验证。
- `verify` 只接受普通文件。先核对 SHA-256，再通过 `--records` 复核格式、统计、身份、水位、值类型和关系端点，执行 `--indexes verify`。常驻只读查询检查关系属性。9 组常驻和磁盘查询分别对照期望行、顺序和重数，覆盖主键、属性命中与缺失、出入边、关系过滤和两跳。4 个磁盘计划确认主键和属性索引及两次邻接查找。最后再次核对摘要，期间不做修复。
- `mark` 只接受已验证的未标记原件。以排他新建方式复制到显式指定的 `--output`，核对两份文件后仅打开副本写入。原有分数加一，同时写入回执节点和一条入边。标记限 1 至 80 个可打印字符，不能全为空白。整批提交并关闭后复验 4 节点、5 边、旧分数消失及新分数可查，最后复核原件摘要。
- 上述三项的 `PASS` 退出 0，`FAIL` 退出 1，参数用法错误退出 2。每个 CLI 子进程限时 30 秒，图逻辑字节上限 1 MiB。异常中止或校验失败后可能保留不完整的新文件。仅传输已通过该步校验的已关闭副本，重跑使用新路径。该夹具验证本轮提交和平台之间的指定行为，其他格式、历史版本、业务文件、运行中复制与掉电恢复均需独立验证。

## 四、文件系统检查

在目标卷的普通用户目录中独立执行。省略 `--temp-dir` 时使用系统临时目录。此项创建并清理自己的随机临时子目录，不消费互传文件。

```bash
python3 tools/bench/portable.py filesystem --cli target/release/pavo --temp-dir exchange
```

Windows 同样指定本机的 Python 和 CLI。收到首个进程实际查询结果后，再启动第二个进程试开。独占写者须阻止读、写和索引验证，共享读者须允许其他只读查询并阻止写和重建。关闭写者后以写模式重开，检查节点数。关闭所有进程后重命名中文路径、核对摘要和内容，并在另一个超过 260 字符的路径上测试读写打开。仅当准备长路径时系统明确报告路径过长才跳过该项，准备成功后 CLI 打开失败记为失败。

只读检查只改临时副本和专用子目录。POSIX 使用文件权限 `0444` 和目录权限 `0555`，Windows 设置文件只读属性，通过系统 `icacls.exe` 仅在新建子目录禁止新建文件和目录，不向子项继承，不更改传入目录的权限。脚本先实际探测能否打开写句柄及新建文件，确认权限有效后才要求 CLI 分别拒绝写打开和创建。目录或文件仍可写时相应检查记为 `SKIP`，例如特权用户绕过权限，或卷不支持目录 ACL。读打开、索引校验和内容摘要仍须通过。

所有检查成功时 `PASS` 退出 0。任一跳过且无失败时 `INCOMPLETE` 退出 2，换普通用户或支持相应权限的目标卷补验。失败时 `FAIL` 退出 1，保留错误信息并在重跑前确认上次临时文件是否已清理。
