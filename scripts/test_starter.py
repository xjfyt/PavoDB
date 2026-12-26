"""Check generated client paths without invoking the generated applications."""
import ast
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


STARTER = Path(__file__).resolve().parents[1] / "skills/pavodb-integrate/scripts/starter.py"


class Starter(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name).resolve()
        self.root = self.work / "Pavo 示例's RUNNER_PATH"
        for name in ("crates/pavodb/Cargo.toml", "tools/python/pavodb.py",
                     "tools/typescript/pavodb.ts", "tools/typescript/wire.ts"):
            f = self.root / name
            f.parent.mkdir(parents=True, exist_ok=True)
            f.touch()
        self.runner = self.work / "发布 程序's ROOT_PATH MODULE_URL" / "pavo-runner.exe"
        self.runner.parent.mkdir()
        self.runner.touch()

    def generate(self, language, *extra, error=None):
        out = self.work / language
        reply = subprocess.run(
            [sys.executable, STARTER, "--root", self.root, "--language", language,
             "--output", out, *extra],
            cwd=self.work, stdin=subprocess.DEVNULL, capture_output=True,
            env=dict(os.environ, PYTHONUTF8="1"), text=True, encoding="utf-8", timeout=30)
        if error is None:
            self.assertEqual(reply.returncode, 0, reply.stderr)
            self.assertEqual(Path(reply.stdout.strip()), out)
        else:
            self.assertEqual(reply.returncode, 2, reply.stderr)
            self.assertIn(error, reply.stderr)
        return out

    def assert_paths(self, runner, *args):
        py = (self.generate("python", *args) / "main.py").read_text("utf-8")
        nodes = list(ast.walk(ast.parse(py)))
        values = [ast.literal_eval(n.value) for n in nodes
                  if isinstance(n, ast.keyword) and n.arg == "runner"]
        self.assertEqual(values, [str(runner)])
        self.assertIn(f"root = Path({str(self.root)!r})", py)
        ts = (self.generate("typescript", *args) / "main.mts").read_text("utf-8")
        self.assertIn(json.dumps((self.root / "tools/typescript/pavodb.ts").as_uri()), ts)
        self.assertIn("runner: " + json.dumps(str(runner)), ts)

    def test_default_allows_building_later(self):
        name = "pavo-runner.exe" if os.name == "nt" else "pavo-runner"
        self.assert_paths(self.root / "target/debug" / name)

    def test_runner_option_resolves_from_callers_directory(self):
        self.assert_paths(self.runner, "--runner", self.runner.relative_to(self.work))

    def test_invalid_runner_creates_nothing(self):
        for language, value, why in (("python", "missing", "file"),
                                     ("typescript", self.runner.parent, "file"),
                                     ("rust", self.runner, "embedded")):
            with self.subTest(language=language):
                out = self.generate(language, "--runner", value, error=why)
                self.assertFalse(out.exists())

    def test_existing_project_is_untouched(self):
        out = self.generate("rust")
        path = out / "src/main.rs"
        path.write_bytes(b"local edits")
        self.generate("rust", error="new directory")
        self.assertEqual(path.read_bytes(), b"local edits")


if __name__ == "__main__":
    unittest.main()
