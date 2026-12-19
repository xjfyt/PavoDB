"""精确定位 Rust 测试，显式区分没有匹配、跳过、构建失败与断言失败。"""

from pathlib import Path
import subprocess

from runner_cases import Difference, require


ROOT = Path(__file__).resolve().parents[2]


def rust_source(spec):
    package, target = spec["package"], spec["target"]
    if (package, target) == ("pavodb-storage", "lib"):
        # 与 Rust 模块路径同步，如 tests::index::name。
        module = "/".join(spec["test"].split("::")[:-1])
        if module == "index/tests":
            module = "tests/index"
        elif module.startswith("index/tests/"):
            module = module.removeprefix("index/")
        return f"prototypes/storage/src/{module}.rs"
    if package == "pavodb":
        return f"crates/pavodb/tests/{target}.rs"
    raise ValueError(f"unknown Rust test target {package}/{target}")


def verify_rust(output, name):
    lines = output.splitlines()
    require(lines.count("running 1 test") == 1, "expected exactly one Rust test")
    require(lines.count(f"test {name} ... ok") == 1, f"missing or skipped Rust test {name}")
    require(sum(line.startswith("test result: ok. 1 passed; 0 failed; 0 ignored;") for line in lines) == 1,
            "Rust harness did not confirm the assertion")


def check_rust(spec, release=False):
    name = spec["test"]
    args = ["cargo", "test", "--locked", "-j", "2", "-p", spec["package"]]
    if release:
        args.append("--release")
    if spec["features"]:
        args.extend(["--features", ",".join(spec["features"])])
    args.extend(["--lib"] if spec["target"] == "lib" else ["--test", spec["target"]])
    result = subprocess.run([*args, name, "--", "--exact", "--format", "pretty", "--color", "never"],
                            cwd=ROOT, capture_output=True, timeout=900)
    output = result.stdout.decode("utf-8", errors="replace")
    if result.returncode and "test result: FAILED" in output:
        raise Difference(f"Rust assertion failed: {name}")
    result.check_returncode()
    verify_rust(output, name)
    return {"exact": name, "features": spec["features"], "profile": "release" if release else "test"}
