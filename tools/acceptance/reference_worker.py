"""在独立的原版进程内打开 Windows 迁移夹具。每次连接只打开一个文件。"""

from itertools import chain
import json
import os
from pathlib import Path
import sys


def fixture_open(line):
    request = json.loads(line)
    path = Path(request["path"])
    # 仅限 roundtrip.py 创建的原件、导出副本和回导目标。无第二次尝试。
    if (request.get("op") != "open" or not path.is_absolute()
            or path.name not in {"source", "snapshot", "graph"}):
        raise ValueError("unexpected reference fixture")
    if request["path"].isascii():
        return line
    os.chdir(path.parent)
    request["path"] = path.name
    return json.dumps(request) + "\n"


def main():
    # 更改工作目录前从仓库加载原版驱动。原版版本检查、结果编码及关停仍由其执行。
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "conformance"))
    import reference

    first = fixture_open(sys.stdin.readline())
    sys.stdin = chain([first], sys.stdin)
    return reference.main()


if __name__ == "__main__":
    sys.exit(main())
