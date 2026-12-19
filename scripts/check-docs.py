"""Check the repository's Markdown structure and local navigation, offline."""
import re
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"
NUMBERS = "一 二 三 四 五 六 七 八 九 十 十一 十二 十三 十四 十五 十六 十七 十八 十九 二十".split()
errors = []
links = {}
pages = [ROOT / "README.md", ROOT / "AGENTS.md", *sorted(DOCS.rglob("*.md"))]
for group in ("prototypes", "tools", "crates"):
    pages.extend(sorted((ROOT / group).glob("*/README.md")))


def error(path, reason):
    errors.append(f"{path.relative_to(ROOT)}: {reason}")


def check(path):
    if not path.is_file():
        error(path, "缺少入口")
        return
    rel = path.relative_to(ROOT)
    dated = rel.parts[:2] == ("docs", "09-archive") and len(rel.parts) > 3
    source = rel.parts[:3] == ("docs", "07-inspired", "projects")
    if path.is_relative_to(DOCS):
        if "superpowers" in rel.parts:
            error(path, "不使用此目录")
        if dated:
            pattern = r"\d{4}-\d{2}-\d{2}-[a-z0-9]+(?:-[a-z0-9]+)*\.md"
        elif source:
            pattern = r"[a-z0-9]+(?:-[a-z0-9]+)*\.md"
        else:
            pattern = r"\d\d-[a-z0-9]+(?:-[a-z0-9]+)*\.md"
        if rel.as_posix() != "docs/README.md" and not re.fullmatch(pattern, path.name):
            error(path, "文件命名不符合所在分区规则")
    text = path.read_text(encoding="utf-8")
    if not text.startswith("# "):
        error(path, "缺少页首标题")
    if dated:
        if not re.search(r"\b(CURRENT|DRAFT|SUPERSEDED|ARCHIVED)\b", text[:450]):
            error(path, "缺少状态")
    elif path.name != "AGENTS.md":
        if "**维护提示**" not in text or not re.search(
            r"\*\*最后验证\*\* — \d{4}-\d{2}-\d{2}", text
        ):
            error(path, "缺少维护信息")
    counts, prev, fenced = [0] * 6, 0, False
    links[path] = set()
    for n, line in enumerate(text.splitlines(), 1):
        if line.startswith("```"):
            if not fenced and not line[3:].strip():
                error(path, f"{n} 未指定代码块语言")
            fenced = not fenced
            continue
        if fenced:
            continue
        if match := re.match(r"^(#+) +(.*)", line):
            level, title = len(match[1]), match[2]
            if level > 5 or level > prev + 1:
                error(path, f"{n} 标题跳级或过深")
                continue
            prev = level
            counts[level] += 1
            counts[level + 1:] = [0] * (5 - level)
            i = counts[level]
            if level == 1:
                if i > 1:
                    error(path, f"{n} 重复一级标题")
                continue
            if i > 20 and level in (2, 5):
                error(path, f"{n} 请拆分过长章节")
                continue
            prefix = {2: lambda: NUMBERS[i-1] + "、", 3: lambda: f"{i}、",
                      4: lambda: f"（{i}）", 5: lambda: chr(0x245F+i) + "、"}[level]()
            if not title.startswith(prefix):
                error(path, f"{n} 应以 {prefix} 开始")
        for ref in re.findall(r"\]\(([^)\s]+)\)", line):
            if ref.startswith(("https://", "http://", "mailto:", "#")):
                continue
            dest = (path.parent / unquote(ref.split("#")[0])).resolve()
            if (ref.startswith(("/", "file:")) or not dest.is_relative_to(ROOT)
                    or not dest.is_file()):
                error(path, f"{n} 无效本地链接 {ref}")
            else:
                links[path].add(dest)
    if fenced:
        error(path, "未关闭代码块")


for page in pages:
    check(page)
seen, queue = set(), [ROOT / "README.md"]
while queue:
    current = queue.pop()
    if current not in seen:
        seen.add(current)
        queue.extend(links.get(current, ()))
for page in pages:
    if page not in seen:
        error(page, "根入口无法到达")
if errors:
    print("\n".join(errors), file=sys.stderr)
    sys.exit(1)
print(f"通过 {len(pages)} 页文档的结构与本地导航检查")
