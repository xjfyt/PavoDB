# RDF N-Triples 导入与回导

> **对应代码** — [转换器](ntriples.py) 通过 [Python 客户端](../python/README.md) 操作 PavoDB 开发版，[回归用例](test_ntriples.py) 覆盖语法、作用域、事务与文件边界
> **维护提示** — 改变映射、上限、语法或 CLI 时同步调整示例和回归
> **最后验证** — 2026-12-19（代码复核，实际运行见集中验证记录）

## 一、导入、查询与回导

适用于小型离线 RDF 图。使用 Python 3.9+ 和本仓同版运行器，在仓库根目录执行。示例以同一空白节点连接两篇文章与一个主题，保留双语标签、带类型的页码和引文中的换行。

```bash
cargo build --locked -p pavodb -p pavodb-runner
export PAVO_RUNNER="$PWD/target/debug/pavo-runner"
work=$(mktemp -d)
python3 tools/rdf/ntriples.py import "$work/demo.pavo" tools/rdf/example.nt
echo "MATCH (s:RdfTerm)-[p:RdfTriple]->(o:RdfTerm) WHERE p.predicate='urn:name' RETURN s.value, o.value, o.lang ORDER BY o.lang" | target/debug/pavo "$work/demo.pavo"
python3 tools/rdf/ntriples.py export "$work/demo.pavo" "$work/out.nt"
python3 tools/rdf/ntriples.py import "$work/check.pavo" "$work/out.nt"
```

[示例图](example.nt) 含 6 条三元组。查询返回英文和中文标签，语言分别为 `en`、`zh-cn`。可把全局选项 `--runner target/debug/pavo-runner` 放在 `import` 或 `export` 之前替代环境变量。命令成功后输出动作和去重后的三元组数，出错时返回非零。

一次导入多个独立文档时，在新数据库路径之后依次指定各个输入文件。需要按原文档合并空白节点的分片应先合为一份文档。

```bash
printf '%s\n' '_:topic <urn:name> "另一主题"@zh .' > "$work/other.nt"
python3 tools/rdf/ntriples.py import "$work/union.pavo" tools/rdf/example.nt "$work/other.nt"
```

可在同一个终端继续按中文标签检索。RDF 文本存储在 `value`，谓词在 `predicate`。从字面量反向经过主题和提到它的文章，得到 `urn:paper:1` 与 `urn:paper:2`。同一跳数还可能出现其他语言的标签，提交给模型前按路径中的谓词与方向核实。

```bash
PYTHONPATH=tools/python python3 - "$work/demo.pavo" <<'PY'
import sys
from pavodb import Session
with Session(sys.argv[1], read_only=True) as db:
    articles = db.query(
        "MATCH (p:RdfTerm)-[m:RdfTriple]->(t:RdfTerm)-[n:RdfTriple]->(v:RdfTerm) "
        "WHERE m.predicate=$a AND n.predicate=$b AND v.value=$c "
        "RETURN p.value AS article ORDER BY article",
        {"a":"urn:mentions", "b":"urn:name", "c":"树冠覆盖"})
    hits = db.call("rag.context", {
        "query":"树冠覆盖", "fields":["value"], "evidenceField":"predicate",
        "hops":2, "directed":False, "topK":1})
    candidates = {r["snippet"] for r in hits.records() if r["hops"] == 2}
    assert articles.rows == [["urn:paper:1"], ["urn:paper:2"]]
    assert all(row[0] in candidates for row in articles.rows)
    print(articles.rows)
PY
```

## 二、图映射与语义

按 [W3C RDF 1.1 N-Triples 推荐标准](https://www.w3.org/TR/2014/REC-n-triples-20140225/) 的三元组集合语义导入。所有字段均为 `STRING`，未使用的字段存空串。

| 对象 | 存储与查询 |
|---|---|
| 主语与宾语 | 共用 `RdfTerm(id, kind, value, lang, datatype)`，`id` 是库内生成的主键。跨库核对时使用 RDF 术语，不依赖这个键 |
| IRI | `kind='iri'`，`value` 存去掉尖括号并解码 Unicode 转义后的原值，不做 URL 归一化或网络访问 |
| 空白节点 | `kind='blank'`，`value` 是去掉 `_:` 的标签。单文档保留原名，多文档按顺序增加 `d0_`、`d1_` 等前缀。同一文档内同名表示同一点 |
| 字面量 | `kind='literal'`，`value` 存词法形式，例如页码 `006`。`lang` 存小写语言标签，`datatype` 存完整数据类型 IRI。普通字符串使用 `xsd:string`，语言字符串使用 `rdf:langString` |
| 谓词 | 每个不同三元组映射成一条由主语指向宾语的 `RdfTriple` 关系，`predicate` 存完整谓词 IRI，可在查询中按参数筛选 |

同一字面量的转义写法不影响身份。简单字符串与显式 `xsd:string` 合并，语言、类型或词法形式有差异的对象分别保留。回导按术语排序并重新转义，省略普通字符串的类型标注。注释、原始空白、顺序及重复行会丢弃。合并文档后只回导一个 RDF 图，不能重建各文档来源。

## 三、事务、资源与拒绝条件

- `import` 仅创建新文件。CLI 在打开数据库前解析所有输入，使用一次显式写事务建表、分批插入并读回完整三元组集核对。核对失败回滚。首次打开后若中途失败，可能留下空库或不完整文件。提交结果不明时先重开核实，勿自动重放。
- `export` 使用只读文件和读事务，仅读取上述两张表。表结构不符、字段非法、主语为字面量、重复术语或三元组、孤立术语都将报错。先在目标同目录暂存，再用硬链接发布到新路径。目标已存在或文件系统不支持硬链接时拒绝发布。请在可信本地私有目录使用已关闭的测试副本。
- 输入总计与重新序列化的 UTF-8 文件各不超过 4 MiB，单行不超过 65,536 个 Unicode 字符，去重后不超过 10,000 个三元组。全图在客户端内存中处理。每批最多 256 行，按估算的 JSON 字节数进一步切分。运行器的工作量和结果大小限制仍生效。
- 只接受 UTF-8 单图 N-Triples，要求绝对 IRI。拒绝相对引用、前缀声明、裸数字、未知转义、代理码点、命名图、嵌套三元组等。检查 IRI 和语言标签的基本词法，不完整验证 RFC 3987、BCP 47 或类型值域。不会自动执行 RDFS、OWL 推理或把谓词生成表名。

## 四、集中验证

从仓库根目录执行以下命令。默认运行器为 `target/debug/pavo-runner`，可用 `PAVO_RUNNER` 覆盖。用例在内存图和临时目录执行，不访问外部数据。

```bash
python3 -m unittest discover -s tools/rdf
```
