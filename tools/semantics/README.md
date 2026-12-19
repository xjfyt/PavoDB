# 独立语义验证

> **维护提示** — 固定语料版本、引擎、断言或分母变更时同步检查原始报告
> **最后验证** — 2026-12-20

## 一、RDF 1.1

在仓库根目录构建 `cargo build --release --locked -p pavodb-knowledge`。单独准备 Python 3.11、`rdflib==7.2.1` 和 [W3C RDF Tests](https://github.com/w3c/rdf-tests/tree/ab6f47a1c81b1259d579233ec8be4afd35842e33) 的干净工作树，关闭换行转换并固定到该提交。套件只读本地文件，报告路径必须不存在。Windows 为程序加 `.exe`。

```bash
python -m unittest discover -s tools/semantics
python tools/semantics/rdf11.py --checkout "$fixtures/rdf-tests" --cli target/release/pavo-knowledge --report "$reports/rdf11.json"
```

按 RDF 1.1 目录的三个原始 manifest 枚举 70 个 N-Triples、87 个 N-Quads 和 313 个 Turtle 用例。正例必须成功，负例必须在解析阶段被拒绝，带预期图的用例还须验证图同构。语法正例只要求可解析。独立 RDFLib 结果按同构、双方拒绝、额外接受、额外拒绝和图差异分别记录，不能用某个实现的宽松解析替换语料的预期。语言标签忽略大小写，简单字符串与 xsd:string 同义，其他词法形式保留。N-Quads 以独立陈述节点编码四元组，保留图名、默认图与跨位置空白节点身份。
