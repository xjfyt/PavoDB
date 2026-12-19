# 本地构建与验证

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`scripts/check-docs.py`
> **维护提示** — 工作区成员、构建工具或校验脚本改变时更新
> **最后验证** — 2026-12-19

## 一、常规检查

在项目根目录使用以下命令，退出码应为零。工具链已安装时当前无须下载第三方库。

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo doc --locked --workspace --no-deps
cargo tree --locked --workspace -e normal,build
python3 scripts/check-docs.py
python3 scripts/test_check_docs.py
git diff --check
git diff --cached --check
```

## 二、证据范围

记录工具链、平台和实际测试数量。空测试集只说明框架可运行。脚本检查本地文件，不访问网络，不验证 Markdown 锚点和实现语义。当前没有发行二进制、Docker 镜像或远程测试通过的声明。
