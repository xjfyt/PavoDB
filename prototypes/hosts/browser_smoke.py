"""Optional Chromium check for the graph, search, neighbor expansion and data views."""
import argparse
from pathlib import Path
import subprocess
import tempfile
import threading

from playwright.sync_api import sync_playwright, expect

from viewer import Snapshot, serve


def exercise(page, url):
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.set_default_timeout(8000)
    page.goto(url)
    expect(page.locator("footer")).to_contain_text("6 节点 / 7 关系")
    page.locator("#search input").fill("树冠覆盖")
    page.locator("#search button").click()
    expect(page.locator("footer")).to_contain_text("1 节点 / 0 关系")
    page.locator("canvas").click()
    expect(page.locator("#detail")).to_contain_text("树冠覆盖")
    page.locator("#expand").click()
    expect(page.locator("footer")).to_contain_text("3 节点 / 2 关系")
    page.locator("#table").click()
    expect(page.locator("#sheet tr")).to_have_count(3)
    page.locator("#raw").click()
    expect(page.locator("#sheet pre")).to_contain_text("第 6 页")
    page.locator("#graph").click()
    page.locator("#all").click()
    expect(page.locator("footer")).to_contain_text("6 节点 / 7 关系")
    if errors or page.evaluate("document.documentElement.scrollWidth > window.innerWidth"):
        raise RuntimeError(f"JavaScript error or horizontal overflow: {errors}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", default="target/debug/pavo-runner")
    cli.add_argument("--shell", default="target/debug/pavo")
    cli.add_argument("--chromium")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "test.pavo"
        script = Path(__file__).resolve().parents[2] / "examples" / "knowledge.cypher"
        subprocess.run([args.shell, path], input=script.read_bytes(), check=True,
                       stdout=subprocess.DEVNULL, timeout=30)
        snapshot = Snapshot(args.runner, path)
    with serve(snapshot) as server, sync_playwright() as pw:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            browser = pw.chromium.launch(executable_path=args.chromium)
            for width, height in ((1360, 800), (390, 844)):
                page = browser.new_page(viewport=dict(width=width, height=height))
                exercise(page, f"http://127.0.0.1:{server.server_port}/")
                print(f"Chromium {browser.version} {width}x{height} OK")
                page.close()
            browser.close()
        finally:
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    main()
