# 开发起步

> **维护提示** — 依赖、最低工具版本或初次构建命令变化时更新
> **最后验证** — 2026-12-19

## 一、取得工作区

本地需要 Git、rustup 和 Python 3.9 或以上版本。首次安装工具链需要可用的下载源。

```bash
git clone https://github.com/xjfyt/PavoDB.git
cd PavoDB
rustup toolchain install 1.98.1 --profile minimal --component rustfmt,clippy
cargo check --workspace --locked
python3 scripts/check-docs.py
```

## 二、可以验证什么

按[首页示例](../../README.md)运行内存图、持久化图和可选浏览器。通过[集中检查](../06-build/01-local-checks.md)验证 Rust、Python 和原版对照。后续任务按[实施台账](../08-progress/01-status.md)推进。不要用个人数据库试验未验证的打开或升级逻辑。
