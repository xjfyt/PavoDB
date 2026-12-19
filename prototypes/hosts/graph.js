"use strict";
const $ = selector => document.querySelector(selector);
const canvas = $("canvas"), ctx = canvas.getContext("2d");
const nodes = new Map(), edges = new Map(), colors = new Map();
const palette = ["#087f73", "#ca7034", "#5f68bd", "#9e4378", "#277bb0", "#597839"];
let selected, data, mode = "graph", sequence = 0;
const format = value => JSON.stringify(value, null, 2);
const nameOf = n => {
  const p = n.properties, value = p.name ?? p.code ?? p.id ?? n.id;
  return String(value?.$int64 ?? value);
};

async function api(path, body) {
  const response = await fetch("/api/" + path, {
    method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify(body)
  });
  const result = await response.json();
  if (!response.ok) throw Error(result.error);
  return result;
}

function choose(item) {
  selected = item;
  $("#detail").textContent = item ? format(item) : "点选节点查看详情，可拖动节点调整位置。";
  $("#expand").hidden = !item || !nodes.has(item.id);
  draw();
}

function layout(fixed) {
  const group = [...nodes.values()];
  // Relax only newly introduced nodes so expansion keeps the mental map intact.
  for (let pass = 0; pass < 80; pass++) {
    for (const a of group) {
      if (fixed.has(a.id)) continue;
      let dx = -a.x * .02, dy = -a.y * .02;
      for (const b of group) {
        if (a === b) continue;
        const x = a.x - b.x, y = a.y - b.y, d = Math.max(1, x*x + y*y);
        dx += x * 350 / d;
        dy += y * 350 / d;
      }
      for (const e of edges.values()) {
        if (a.id !== e.source && a.id !== e.target) continue;
        const b = nodes.get(a.id === e.source ? e.target : e.source);
        dx += (b.x - a.x) * .07;
        dy += (b.y - a.y) * .07;
      }
      a.x += Math.max(-15, Math.min(15, dx));
      a.y += Math.max(-15, Math.min(15, dy));
    }
  }
}

function draw() {
  if (canvas.hidden) return;
  const w = canvas.clientWidth, h = canvas.clientHeight, ratio = window.devicePixelRatio;
  canvas.width = w * ratio;
  canvas.height = h * ratio;
  ctx.scale(ratio, ratio);
  ctx.font = "12px system-ui";
  ctx.textAlign = "center";
  if (!nodes.size) {
    ctx.fillText("暂无图数据，可选择节点类型或切换表格。", w/2, h/2);
    return;
  }
  const group = [...nodes.values()];
  const xs = group.map(n => n.x), ys = group.map(n => n.y);
  const l = Math.min(...xs), t = Math.min(...ys);
  const width = Math.max(...xs) - l, height = Math.max(...ys) - t;
  const scale = Math.max(.08, Math.min(2, (w-90)/(width || 1), (h-96)/(height || 1)));
  for (const n of group) {
    n.px = w/2 + (n.x-l-width/2)*scale;
    n.py = h/2 + (n.y-t-height/2)*scale;
    n.scale = scale;
  }
  const lanes = new Map();
  for (const e of edges.values()) {
    const a = nodes.get(e.source), b = nodes.get(e.target), key = a.id + "/" + b.id;
    const lane = lanes.get(key) || 0;
    lanes.set(key, lane+1);
    const length = Math.hypot(a.px-b.px, a.py-b.py);
    const bend = 14 + lane*21;
    const x = (a.px+b.px)/2 + (a.py-b.py)*bend/(length || 1);
    const y = (a.py+b.py)/2 + (b.px-a.px)*bend/(length || 1);
    ctx.strokeStyle = selected?.id === e.id ? "#087f73" : "#94aeba";
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.moveTo(a.px, a.py);
    if (a === b) ctx.bezierCurveTo(x-42, y-45-bend, x+42, y-45-bend, x, y);
    else ctx.quadraticCurveTo(x,y,b.px,b.py);
    ctx.stroke();
    if (a !== b) {
      ctx.save();
      ctx.translate(b.px, b.py);
      ctx.rotate(Math.atan2(b.py-y,b.px-x));
      ctx.fillStyle = ctx.strokeStyle;
      ctx.beginPath();
      ctx.moveTo(-11,0); ctx.lineTo(-19,4); ctx.lineTo(-19,-4);
      ctx.fill();
      ctx.restore();
    }
    if (edges.size <= 16 && length > 84) {
      ctx.fillStyle = "#4c6778";
      ctx.fillText(e.label, x, y, 88);
    }
  }
  for (const n of group) {
    ctx.fillStyle = colors.get(n.properties._labels[0]) || palette[0];
    ctx.beginPath();
    ctx.arc(n.px,n.py,11,0,Math.PI*2);
    ctx.fill();
    ctx.lineWidth = 3;
    ctx.strokeStyle = selected?.id === n.id ? "#153c4b" : "#fff";
    ctx.stroke();
    ctx.fillStyle = "#10394a";
    if (group.length < 40 || selected?.id === n.id)
      ctx.fillText(nameOf(n), n.px, n.py+28, 85);
  }
}

function child(parent, tag, text) {
  const el = document.createElement(tag);
  el.textContent = text;
  parent.append(el);
  return el;
}

function render() {
  const sheet = $("#sheet");
  for (const key of ["graph","table","raw"])
    $("#"+key).setAttribute("aria-pressed", String(mode === key));
  canvas.hidden = mode !== "graph";
  sheet.hidden = !canvas.hidden;
  sheet.replaceChildren();
  if (!data) return;
  if (mode === "raw") child(sheet, "pre", format(data));
  if (mode === "table") {
    const table = child(sheet, "table", "");
    const head = table.insertRow();
    data.columns.forEach(col => child(head, "th", col));
    for (const row of data.rows) {
      const tr = table.insertRow();
      for (const item of row) {
        const td = tr.insertCell();
        if (!item?.properties) td.textContent = String(item);
        else child(td, "button", item.label || nameOf(item)).onclick = () => choose(item);
      }
    }
  }
  draw();
  $("footer").textContent = mode === "graph"
    ? `画布 · ${nodes.size} 节点 / ${edges.size} 关系${data.truncated ? " · 部分结果" : ""}`
    : `最近一次请求 · ${data.rows.length} 行${data.truncated ? " · 部分结果" : ""}`;
}

async function load(request, append = false) {
  const current = ++sequence;
  try {
    const result = await api("execute_cypher", {request});
    if (current !== sequence) return;
    if (!append) {
      nodes.clear(); edges.clear(); choose(null);
    } else if (nodes.size + result.nodes.length > 200 || edges.size + result.edges.length > 300) {
      throw Error("画布达到上限，请重新选择分类。");
    }
    data = result;
    const fixed = new Set(nodes.keys());
    for (const n of data.nodes) {
      const angle = nodes.size * 2.4;
      if (!nodes.has(n.id)) nodes.set(n.id, {...n, x:100*Math.cos(angle), y:100*Math.sin(angle)});
    }
    for (const e of data.edges) edges.set(e.id,e);
    layout(fixed);
    mode = "graph";
    render();
  } catch (err) {
    if (sequence === current) $("footer").textContent = err.message;
  }
}

let drag;
canvas.onpointerdown = event => {
  drag = [...nodes.values()].find(n => Math.hypot(n.px-event.offsetX, n.py-event.offsetY) < 17);
  canvas.setPointerCapture(event.pointerId);
  choose(drag && {id:drag.id, properties:drag.properties});
};
canvas.onpointermove = event => {
  if (!drag) return;
  drag.x += event.movementX / drag.scale;
  drag.y += event.movementY / drag.scale;
  draw();
};
canvas.onlostpointercapture = () => {drag = null;};
new ResizeObserver(draw).observe(canvas);
for (const key of ["graph","table","raw"]) $("#"+key).onclick = () => { mode = key; render(); };
$("#search").onsubmit = event => {
  event.preventDefault();
  load({template:"search", text:$("#search input").value});
};
$("#expand").onclick = () => load({template:"neighbors", ids:[selected.id]}, true);
api("get_schema_stats", {}).then(stats => {
  $("#totals").textContent = `${stats.total_nodes} 节点 / ${stats.total_edges} 关系`;
  for (const [title, template, field, list] of [
    ["节点类型","nodes","label",stats.labels], ["关系类型","relationships","type",stats.rel_types]
  ]) {
    child($("#catalog"),"h3",title);
    list.forEach(({name,count}, i) => {
      const b = child($("#catalog"),"button",name);
      child(b,"small",count);
      b.onclick = () => load({template, [field]:name});
      if (field === "label") colors.set(name,palette[i % palette.length]);
    });
  }
  $("#all").onclick = () => load({template:stats.total_edges ? "relationships" : "nodes"});
  $("#all").click();
}).catch(err => { $("footer").textContent = err.message; });
