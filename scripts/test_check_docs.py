"""Run the documentation checker against small isolated repositories."""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class DocChecks(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "scripts").mkdir()
        (self.root / "docs").mkdir()
        source = Path(__file__).with_name("check-docs.py")
        self.script = self.root / "scripts" / source.name
        shutil.copyfile(source, self.script)
        self.header = "# 标题\n\n> **维护提示** — 测试\n> **最后验证** — 2026-12-19\n"
        (self.root / "README.md").write_text(
            self.header + "[入口](docs/README.md) [协作](AGENTS.md)\n", encoding="utf-8"
        )
        (self.root / "AGENTS.md").write_text("# 协作\n", encoding="utf-8")

    def check(self, body, error=None):
        (self.root / "docs/README.md").write_text(self.header + body, encoding="utf-8")
        run = subprocess.run([sys.executable, "-X", "utf8", str(self.script)], capture_output=True,
                             encoding="utf-8", cwd=self.root)
        if error:
            self.assertEqual(run.returncode, 1)
            self.assertIn(error, run.stderr)
        else:
            self.assertEqual(run.returncode, 0, run.stderr)

    def test_valid(self):
        self.check("## 一、起步\n```bash\n# 不是标题\n```\n### 1、检查\n## 二、结束\n")

    def test_missing_link(self):
        self.check("[缺失](01-missing.md)", "无效本地链接")

    def test_wrong_number(self):
        self.check("## 二、起步", "应以 一、")

    def test_orphan(self):
        (self.root / "docs/01-test.md").write_text(self.header, encoding="utf-8")
        self.check("", "根入口无法到达")

    def test_crate_readme_links(self):
        crate = self.root / "crates/example"
        crate.mkdir(parents=True)
        (crate / "README.md").write_text(self.header + "[Header](include/missing.h)", encoding="utf-8")
        self.check("[API](../crates/example/README.md)", "无效本地链接")

    def test_archive_status(self):
        plans = self.root / "docs/09-archive/plans"
        plans.mkdir(parents=True)
        (plans / "2026-12-19-test.md").write_text("# 测试\n", encoding="utf-8")
        self.check("[计划](09-archive/plans/2026-12-19-test.md)", "缺少状态")


if __name__ == "__main__":
    unittest.main()
