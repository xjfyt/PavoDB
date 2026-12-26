"""Render only verified metrics. No transcript, query or user names enter the page."""
from base64 import b64encode
from hashlib import sha256
from html import escape

LABELS = {"complete": "已完成", "audit": "开库审计", "cancelled": "已取消",
          "budget": "预算不足", "error": "执行失败", "interrupted": "分页中断"}


def ns(value):
    if value is None:
        return "—"
    for unit, scale in (("s", 1_000_000_000), ("ms", 1_000_000), ("μs", 1_000)):
        if value >= scale:
            text = f"{value / scale:,.3f}".rstrip("0").rstrip(".")
            return f'<span title="{value:,} ns">{text} {unit}</span>'
    return f"{value} ns"


def metrics(*pairs):
    cells = []
    for label, value in pairs:
        text = f"{value:,}" if type(value) is int else value
        cells.append(f"<div><dt>{label}</dt><dd>{text}</dd></div>")
    return "<dl>" + "".join(cells) + "</dl>"


def bar(value, maximum, kind="actual"):
    if value is None:
        return "—"
    return (f'<span class="number">{value:,}</span><progress aria-hidden="true" class="{kind}" '
            f'value="{value}" max="{max(maximum, 1)}"></progress>')


def plan(ops):
    if not ops:
        return '<p class="note">未记录访问计划。</p>'
    labels = ["访问步骤", "调用", "估计总读取", "实际总读取", "节点解码", "边解码"]
    head = "".join(f'<th scope="col">{label}</th>' for label in labels)
    rows = []
    for i, op in enumerate(ops, 1):
        direction = {"in": " · 入边", "out": " · 出边"}.get(op.get("direction"), "")
        name = escape(op["operator"]) + direction
        cells = ["—"] * 5
        if "calls" in op:
            calls, estimate, actual = op["calls"], op["estimatedReads"], op["actualReads"]
            total = None if estimate is None else estimate * calls
            maximum = max(actual, total or 0)
            expected = bar(total, maximum, "estimate")
            if estimate is not None:
                expected += f'<small>每次 {estimate:,}</small>'
            cells = [f'{calls:,}', expected, bar(actual, maximum),
                     f'{op["nodeRecords"]:,}', f'{op["edgeRecords"]:,}']
        values = "".join(f'<td data-name="{label}">{value}</td>' for label, value in zip(labels[1:], cells))
        rows.append(f'<tr><th scope="row"><b>{i:02}</b> {name}</th>{values}</tr>')
    return f"""<h3>执行计划</h3>
    <table><thead><tr>{head}</tr></thead><tbody>{"".join(rows)}</tbody></table>
    <p class="note">估计总读取取每次估值与调用次数的乘积。两条横线在同一步骤内对比。
    实际读取按逻辑访问计，解码次数含重复校验。横杠表示无估值或不适用。</p>"""


def clocks(item):
    timing = item["timing"]
    info = [("单次开库", ns(item["openNs"]))] if "openNs" in item else []
    if timing is not None:
        info.extend([("执行总时长", ns(timing["elapsedNs"])), ("其中批次回调", ns(timing["consumerNs"])),
                     ("首行产生", ns(timing.get("firstRowNs"))), ("末行产生", ns(timing.get("lastRowNs")))])
        note = "首末行从查询解析前开始计时。执行总时长包含回调，会话回调含发送与等待确认。"
    else:
        note = "未采集逐行时间。可用 --timing 或会话 timing 选项启用。"
    return '<h3>时间分布</h3>' + (metrics(*info) if info else "") + f'<p class="note">{note}</p>'


def opening(a):
    times = metrics(("开库总时长", ns(a["openNs"])), ("其中完整审计", ns(a["auditNs"])),
                    ("节点遍历", ns(a["nodePassNs"])), ("边遍历", ns(a["edgePassNs"])),
                    ("收尾", ns(a["finishNs"])))
    keys = metrics(("主键", a["primaryKeys"]), ("属性键", a["propertyKeys"]),
                   ("出边键", a["outgoingKeys"]), ("入边键", a["incomingKeys"]))
    checks = metrics(("节点", a["nodes"]), ("边", a["edges"]),
                     ("端点核对", a["endpointChecks"]), ("其中缓存命中", a["endpointHits"]))
    paths = "".join(f'<div>{label}{bar(a[key + "Edges"], a["edges"])}</div>'
                    for key, label in (("dense", "连续"), ("packed", "压缩"),
                                       ("wide", "全宽"), ("direct", "直接核对")))
    return f"""{times}
    <p class="note">遍历含相应的索引核对。收尾含剩余邻接批次与总数核对。</p>
    <h3>实体与端点</h3>{checks}<h3>已核对的索引键</h3>{keys}
    <h3>邻接核对方式</h3><div class="paths">{paths}</div>"""


def group(item):
    return item["status"] if item["status"] in ("complete", "audit") else "partial"


def body(item):
    if group(item) == "audit":
        return opening(item["audit"])
    if item["status"] == "interrupted":
        return (f'<p class="warning">缺少有效的统计结束帧。已收到 {item["pages"]:,} 页，'
                f'共 {item["received"]:,} 行。请丢弃这些临时结果。</p>')
    notice = ""
    if group(item) == "partial":
        notice = (f'<p class="warning">本次未完成。客户端收到 {item["pages"]:,} 页，'
                  f'共 {item["received"]:,} 行。请丢弃临时结果，以下仅保留中止前的计量。</p>')
    values = metrics(("通过过滤", item["matchedRows"]),
                     ("输出行" if not notice else "交给回调的行", item["rows"]),
                     ("回调批次", item["batches"]), ("预算步数", item["steps"]), ("计费字节", item["bytes"]))
    return notice + values + plan(item["operators"]) + clocks(item)


def digest(text):
    return b64encode(sha256(text.encode()).digest()).decode()


def render(items):
    blocks, options = [], []
    for i, item in enumerate(items, 1):
        label = LABELS[item["status"]]
        title = f'输入 {item["source"]} · 记录 {i:02}'
        if "revision" in item:
            title += f' · 修订 {item["revision"]}'
        options.append(f'<option value="{i}">{title}　{label}</option>')
        blocks.append(f'<article id="entry{i}" data-group="{group(item)}">'
                      f'<h2><span>{label}</span>{title}</h2>{body(item)}</article>')
    buttons = []
    for key, name in (("all", "全部"), ("complete", "已完成"), ("partial", "未完成"), ("audit", "审计")):
        count = sum(1 for item in items if key == "all" or group(item) == key)
        disabled = "" if count else " disabled"
        buttons.append(f'<button data-key="{key}"{disabled}>{name} <b>{count}</b></button>')
    return f"""<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'; script-src 'sha256-{digest(SCRIPT)}'; style-src 'sha256-{digest(STYLE)}'">
<title>PavoDB · 查询与审计</title><style>{STYLE}</style></head>
<body><main>
<header><strong><i></i>PavoDB</strong><small>本地离线报告</small></header>
<h1>查询与审计</h1>
<nav aria-label="记录导航" hidden>
<div id="filters">{"".join(buttons)}</div>
<div class="picker"><button id="prev" aria-label="上一条">←</button>
<select id="records" aria-label="选择记录">{"".join(options)}</select>
<button id="next" aria-label="下一条">→</button></div>
</nav>
<div id="current" role="status" class="sr"></div>
{"".join(blocks)}
<footer>修订号仅在同一会话内有效。报告省略查询文本、参数和数据行，仅展示统计。</footer>
</main><script>{SCRIPT}</script></body></html>"""


SCRIPT = """
const select = document.querySelector('#records');
const choices = Array.from(select.options);
const articles = Array.from(document.querySelectorAll('article'));
const buttons = Array.from(document.querySelectorAll('#filters button'));
const prev = document.querySelector('#prev');
const next = document.querySelector('#next');

function show() {
    const i = select.selectedIndex;
    articles.forEach(a => a.hidden = a.id !== 'entry' + select.value);
    document.querySelector('#current').textContent = select.options[i].textContent;
    prev.disabled = i === 0;
    next.disabled = i === select.length - 1;
}

function filter(key) {
    const current = select.value;
    buttons.forEach(b => b.setAttribute('aria-pressed', b.dataset.key === key));
    const available = choices.filter((_, i) => key === 'all' || articles[i].dataset.group === key);
    select.replaceChildren(...available);
    select.value = available.some(o => o.value === current) ? current : available[0].value;
    show();
}

buttons.forEach(b => b.addEventListener('click', () => filter(b.dataset.key)));
select.onchange = show;
prev.onclick = () => { select.selectedIndex--; show(); };
next.onclick = () => { select.selectedIndex++; show(); };
filter('all');
document.querySelector('nav').hidden = false;
"""

STYLE = """
*{box-sizing:border-box}
:root{--ink:#172f38;--dim:#536973;--rule:#dae4e6;--teal:#066a63;--pale:#dff3ee}
body{margin:0;background:#f3f6f7;color:var(--ink);font:15px/1.58 system-ui,"Microsoft YaHei",sans-serif;
     font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
main{width:min(1100px,94%);margin:auto}
header,nav,h2,.picker,#filters{display:flex;align-items:center;gap:10px}
header,nav{justify-content:space-between;flex-wrap:wrap}
header{padding:21px 0 15px;border-bottom:1px solid var(--rule)}
strong{font-size:19px;letter-spacing:-.5px}
i{display:inline-block;width:19px;height:19px;margin-right:10px;vertical-align:-3px;
  background:linear-gradient(90deg,#086960 23%,transparent 23% 38%,#239789 38% 62%,transparent 62% 77%,#86cbbb 77%);
  transform:skew(-12deg)}
small,.note,footer,dt,b{color:var(--dim);font-size:13px}
small{display:block}
h1{font-size:clamp(25px,4vw,34px);margin:22px 0 12px}
h2{font-size:15px;margin:0 0 19px;flex-wrap:wrap}
h2 span{border-radius:5px;color:#0a6259;padding:4px 10px;background:var(--pale);font-size:14px}
[data-group=audit] h2 span{color:#334b86;background:#e7edfe}
h3{font-size:16px;margin:24px 0 10px}
button,select{min-height:42px;padding:7px 12px;background:white;color:var(--ink);font:inherit;
              border:1px solid #c0d0d3;border-radius:8px;cursor:pointer}
button:enabled:hover,select:hover{border-color:var(--teal)}
button:disabled{cursor:default;opacity:.55}
:focus-visible{outline:3px solid #0968c3;outline-offset:3px}
#filters{gap:6px;flex-wrap:wrap}
[aria-pressed=true]{background:var(--ink);color:white;border-color:var(--ink)}
[aria-pressed=true] b{color:#caebe7}
.picker{max-width:100%;gap:6px}
.picker button{font-size:19px;line-height:1}
select{min-width:0;max-width:370px}
article{margin:16px 0 0;padding:clamp(14px,2.6vw,30px);background:white;border-radius:16px;
        border:1px solid var(--rule);box-shadow:0 5px 15px #233a4206}
[data-group=partial] h2 span,.warning{color:#863e0f;background:#fff0de}
.warning{font-size:14px;padding:12px 16px;border-left:3px solid #c0692f;margin:0 0 16px}
dl,.paths{display:grid;grid-auto-columns:minmax(0,1fr);grid-auto-flow:column;
          background:#f1f6f6;border-radius:9px;gap:12px;margin:0;padding:16px}
dd{font-size:clamp(17px,2vw,22px);font-weight:650;margin:3px 0 0}
table{width:100%;border-collapse:collapse;table-layout:fixed;font-size:14px}
th,td{padding:11px 12px;text-align:right;border-bottom:1px solid var(--rule);vertical-align:top}
th:first-child{width:30%;text-align:left}
th:nth-child(2){width:10%}
thead{color:var(--dim);background:#f2f6f7}
tbody th{font:600 13px/1.65 ui-monospace,monospace}
tbody b{margin-right:5px;font-weight:400}
progress{display:block;border:none;width:100%;height:6px;margin:5px auto 3px;appearance:none;
         background:#e8eff1;border-radius:6px;overflow:hidden;--bar:#0c8278}
progress.estimate{--bar:#7587b2}
progress::-webkit-progress-bar{background:#e8eff1}
progress::-webkit-progress-value{background:var(--bar)}
progress::-moz-progress-bar{background:var(--bar)}
.paths .number{float:right;font-weight:bold}
.note{margin:9px 0 0}
footer{padding:20px 0 36px}
.sr{position:absolute;overflow:hidden;clip-path:inset(50%);width:1px;height:1px}
[hidden]{display:none!important}
@media(max-width:820px){
    .picker{width:100%}
    select{flex:1;max-width:none}
    dl,.paths{grid-auto-flow:row;grid-template-columns:repeat(2,minmax(0,1fr))}
    table,tbody{display:block}
    thead{position:absolute;clip-path:inset(50%);width:1px;height:1px;overflow:hidden}
    tr{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px 16px;margin:0 0 12px}
    th:first-child{grid-column:1/-1;width:100%;background:#f2f6f7;border:0;padding:6px}
    td{padding:0 0 7px;text-align:left}
    td:before{content:attr(data-name);display:block;color:var(--dim);font-size:12px}
    td:nth-child(2){grid-column:1/-1}
    td:nth-child(2):before{display:inline;margin-right:10px}
}
@media(max-width:500px){
    #filters{display:grid;width:100%;grid-template-columns:1fr 1fr}
    dd{font-size:16px}
    .paths{grid-template-columns:1fr}
    .picker button{padding:6px 9px}
}
@media print{nav{display:none}article{box-shadow:none;break-inside:avoid}body{background:white}}
"""
