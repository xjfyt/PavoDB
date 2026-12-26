# Rust 与 Python 消费者

## Rust

使用 `pavodb = { path = "../PavoDB/crates/pavodb" }`，相对路径从消费方 Cargo.toml 所在目录计算。可在可复现构建中改为 Git 依赖并固定完整提交。当前工作区声明最低 Rust 1.98，使用 1.98.1 验证。默认启用 `analytics`，`default-features = false` 仅保留图数据库和基础内省。外部工作区可能把依赖解析为与本仓不同的版本，检查实际锁文件。

[rustup 工具链选择](https://rust-lang.github.io/rustup/overrides.html)取决于启动命令的目录和显式指定的版本。仅设置 `--manifest-path` 或引入路径依赖不会让外部项目自动采用 PavoDB 的工具链。可在消费项目目录运行 `rustup show active-toolchain` 和 `rustc -V`，再用已安装的兼容工具链执行，例如 `cargo +1.98.1 run`。未使用 rustup 时用已核实的 Cargo 和 rustc。

```rust
use pavodb::{Database, Params, Result, json};
fn example() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute("CREATE NODE TABLE Topic(id INT64 PRIMARY KEY, name STRING)", Params::new())?;
    let insert = s.prepare("CREATE (:Topic {id:$id, name:$name})")?;
    s.run(&insert, Params::from_iter([("id".into(), json!(3)), ("name".into(), json!("城市绿地"))]))?;
    let out = s.call("rag.search", Params::from_iter([("query".into(), json!("绿地"))]))?;
    assert!(!out.rows.is_empty());
    Ok(())
}
```

`Session` 为同步调用，异步应用将其放在阻塞工作线程。`begin(false)` 启动写事务，期间执行失败需回滚。提交失败且结果不明时先关闭重开，用业务键核对是否落库。单条写入可自动提交。重复导入优先使用主键匹配后 `MERGE` 与 `SET`，主键不可直接修改。参数值用 `Params`，表名和属性名只允许来自已知目录。

## Python

```bash
cargo build --locked -p pavodb-runner --manifest-path "$ROOT/Cargo.toml"
python3 "$SKILL/scripts/starter.py" --root "$ROOT" --language python --output "$work/python-client"
python3 "$work/python-client/main.py"
```

使用独立构建目录时在生成命令中附加 `--runner "$PAVO_RUNNER"`，将变量设为同版本运行器的实际文件路径。相对路径从调用脚本的当前目录解析，生成后固定为绝对路径。脚本只检查文件存在，不执行该程序。仓库或运行器移动后需重新指定路径。

长驻服务显式设置可信的运行器绝对路径。把 `tools/python` 放入项目的受控 Python 模块搜索路径。同一会话由同一线程串行使用。使用 `with Session(path, runner=runner, read_only=True) as db` 打开已关闭的磁盘副本，`db.query(query, params)` 和 `db.call(name, options)` 返回列和行。新建请显式选择新路径并传 `create=True`，写入使用 `with db.transaction(read_only=False):`。不要把不同进程同时当作同一文件的写者。
