// Linux-only peer for tools/python/check_disk_space.py on a disposable volume.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync, realpathSync } from "node:fs";
import { dirname } from "node:path";
import { DiskSession } from "./disk.ts";

const [cli, path, count] = process.argv.slice(2);
assert.equal(process.platform, "linux");
assert.equal(dirname(dirname(realpathSync(path))), process.cwd());
assert.ok(readFileSync("/proc/self/mountinfo", "utf8").split("\n").some(line =>
  line.split(" ")[4] === process.cwd() && line.includes(" - tmpfs pavo-session-enospc ")));
assert.ok(Number.isInteger(Number(count)) && Number(count) > 0 && Number(count) <= 4096);
const db = await DiskSession.open({ cli, path, write: true, timeoutMs: 15000 });
try {
  await db.pin();
  console.log("ready");
  const [message] = await once(process.stdin, "data");
  assert.equal(message.toString(), "go\n");
  const updates = Array.from({ length: Number(count) }, (_, i) => ({ key: i + 1, value: 11 }));
  await assert.rejects(db.set("V", "score", updates),
    { stage: "storage", commitUnknown: true, message: /os error 28/ });
  await assert.rejects(db.info(), /closed/);
} finally {
  await db.close();
}
