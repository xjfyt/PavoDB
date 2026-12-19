# 本地构建与验证

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`scripts/check-docs.py`、`tools/`
> **维护提示** — 工作区成员、构建工具或校验脚本改变时更新
> **最后验证** — 2026-12-19

## 一、集中检查

在根目录执行。首次构建需要下载 Rust 依赖。默认 `cargo build --locked` 仅构建嵌入式项目及其命令行。全工作区额外包含 JSONL 与 Relate 对照，建议独立记录两种耗时。

```bash
cargo build --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo test --locked -p pavodb --no-default-features
cargo clippy --locked -p pavodb --no-default-features --all-targets -- -D warnings
cargo doc --locked --workspace --no-deps
cargo tree --locked -p pavodb -e normal,build
python3 scripts/check-docs.py
python3 scripts/test_check_docs.py
python3 -m unittest discover -s tools/conformance
python3 -m unittest discover -s tools/migration
python3 -m unittest discover -s tools/bench
python3 -m unittest discover -s tools/python
python3 -m unittest discover -s tools/rdf
python3 -m unittest discover -s tools/mcp
node --test tools/typescript/pavodb.test.ts
cargo run --locked --example indexed_search
python3 tools/bench/commit_crash.py --runner target/debug/pavo-runner
python3 prototypes/hosts/test_viewer.py --runner target/debug/pavo-runner
python3 tools/bench/bench.py --runner target/debug/pavo-runner --smoke
git diff --check
git diff --cached --check
```

## 二、原版与候选

按[差分工具](../../tools/conformance/README.md)在隔离环境安装两个指定版本。依次运行以下矩阵。报告写入全新目录，不能提交到仓库。只要存在一个未通过的测试，该次命令就返回非零，请查看所有报告。当前已知差异见[实测记录](../08-progress/04-m2-integration.md)。

```bash
reports=$(mktemp -d)
for ref in kuzu ladybug
do
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-runner --reference "$ref" --storage-tests --report "$reports/b-$ref.json"
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-runner --reference "$ref" --null-parameters --storage-tests --report "$reports/null-$ref.json"
  .local/oracle/bin/python tools/conformance/expressions.py --runner target/debug/pavo-runner --reference "$ref" --report "$reports/expressions-$ref.json"
  .local/oracle/bin/python tools/conformance/run.py --runner target/debug/pavo-relate --reference "$ref" --report "$reports/a-$ref.json"
done
```

## 三、范围

文档检查覆盖根入口、开发指引、正式目录、原型和工具 README 的本地链接和编号，不能验证外网链接和行为。另有[浏览器交互脚本](../../prototypes/hosts/README.md)、[较大合成图基准](../../tools/bench/README.md)与[跨库往返](../../tools/migration/README.md)。本地测试不代表其他平台、远程 CI 或发行二进制已通过。
