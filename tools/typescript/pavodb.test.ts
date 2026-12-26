import test, { type TestContext } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Session, type Transaction } from "./pavodb.ts";

const suffix = process.platform === "win32" ? ".exe" : "";
const runner = process.env.PAVO_RUNNER ?? fileURLToPath(
  new URL("../../target/debug/pavo-runner" + suffix, import.meta.url),
);
const ddl = "CREATE NODE TABLE Paper(id INT64 PRIMARY KEY, name STRING)";
const insert = "CREATE (:Paper {id:$id, name:$name})";
const all = "MATCH (p:Paper) RETURN p.id, p.name ORDER BY p.id";

async function temp(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "pavodb-ts-"));
  t.after(() => rm(dir, { recursive: true, force: true, maxRetries: 8, retryDelay: 80 }));
  return dir;
}

async function memory(t: TestContext) {
  const db = await Session.open({ runner });
  t.after(() => db.close());
  return db;
}

test("explicit writes, high INT64 keys, unchanged read-only file and foreign plans", async t => {
  const path = join(await temp(t), "sample.pavo");
  await assert.rejects(Session.open({ path, runner }), { code: "ENOENT" });
  const db = await Session.open({ runner, path, create: true });
  t.after(() => db.close());
  const max = 9223372036854775807n;
  const min = -9223372036854775808n;
  const name = "文档 'a'\n:commit\n 🦚";
  const plan = await db.prepare(insert);
  await assert.rejects(db.query(ddl), { stage: "transaction" });
  await db.write(async tx => {
    await tx.query(ddl);
    await tx.query(plan, { id: max, name });
    await tx.query(plan, { id: min, name });
  });
  await db.close();
  await db.close();
  await assert.rejects(db.query(all), { stage: "transport" });
  await assert.rejects(Session.open({ runner, path, create: true }), /new path/);
  const bytes = await readFile(path);
  const ro = await Session.open({ runner, path });
  t.after(() => ro.close());
  await assert.rejects(ro.write(() => assert.fail()), { stage: "transaction" });
  await assert.rejects(ro.query(plan), TypeError);
  assert.deepEqual((await ro.query(all, {}, 1)).rows, [[min, name], [max, name]]);
  await ro.close();
  assert.deepEqual(await readFile(path), bytes);
});

test("maxGraphBytes requires a file and a positive bounded integer before spawning", async t => {
  const dir = await temp(t);
  const missing = join(dir, "absent-runner");
  const opts = { runner: missing, path: join(dir, "absent.pavo"), create: true };
  for (const n of [0, -1, 1.5, NaN, Infinity, 2 ** 32 + 1]) {
    await assert.rejects(Session.open({ ...opts, maxGraphBytes: n }), RangeError);
  }
  for (const bad of [null, true, false, "1024", 1024n]) {
    await assert.rejects(Session.open({ ...opts, maxGraphBytes: bad as unknown as number }), TypeError);
  }
  await assert.rejects(Session.open({ runner: missing, maxGraphBytes: 1024 }), /requires a database file/);
});

test("a protected import receipt is rejected before the write can commit", async t => {
  const db = await memory(t);
  let completed = false;
  await assert.rejects(db.write(async tx => {
    await tx.query("CREATE NODE TABLE PavoImportV1(ticket STRING PRIMARY KEY,digest STRING)");
    await tx.query("CREATE (:PavoImportV1 {ticket:'format',digest:'pavodb/import/v1'})");
    completed = true;
  }), { stage: "import", commitUnknown: false });
  assert.equal(completed, true);
  await assert.rejects(db.query("RETURN 1"), /closed/);
});

test("maxGraphBytes is enforced at open and commit without persisting the limit", async t => {
  const path = join(await temp(t), "limits.pavo");
  const db = await Session.open({ runner, path, create: true, maxGraphBytes: 1024 });
  try {
    await db.write(async tx => {
      await tx.query(ddl);
      await tx.query(insert, { id: 1, name: "kept" });
    });
    await assert.rejects(db.write(async tx => {
      await tx.query(insert, { id: 2, name: "rolled back" });
      await tx.query(insert, { id: 3, name: "x".repeat(2048) });
    }), { stage: "storage", commitUnknown: true });
  } finally {
    await db.close();
  }
  // A runner killed on a known quota error could leave the file needing recovery.
  const ro = await Session.open({ runner, path, maxGraphBytes: 1024 });
  try {
    assert.deepEqual((await ro.query(all)).rows, [[1, "kept"]]);
  } finally {
    await ro.close();
  }
  for (const readOnly of [true, false]) {
    await assert.rejects(Session.open({ runner, path, readOnly, maxGraphBytes: 1 }), { stage: "storage" });
  }
  const reopened = await Session.open({ runner, path, readOnly: false });
  try {
    assert.deepEqual((await reopened.query(all)).rows, [[1, "kept"]]);
    await reopened.write(tx => tx.query(insert, { id: 2, name: "x".repeat(2048) }));
  } finally {
    await reopened.close();
  }
});

test("prepared fetch retains duplicate rows, NULL, columns and UTF-8 across frames", async t => {
  const db = await memory(t);
  const stmt = await db.prepare("UNWIND $ids AS x RETURN x");
  const ids = [1, 1, null, 2, 9223372036854775807n];
  for (const size of [1, 3, 20]) {
    assert.deepEqual(await db.query(stmt, { ids }, size), { columns: ["x"], rows: ids.map(x => [x]) });
  }
  assert.deepEqual(await db.query(stmt, { ids: [] }), { columns: ["x"], rows: [] });
  const text = "图谱🦚".repeat(50_000);
  assert.deepEqual((await db.query("RETURN $text AS t", { text })).rows, [[text]]);
});

test("client errors fail closed; pending statements and callback errors roll back", async t => {
  const db = await memory(t);
  await db.write(tx => tx.query(ddl));
  const item = { id: 1, name: "paper" };
  await assert.rejects(db.write(async tx => {
    await tx.query(insert, item);
    await assert.rejects(tx.query(insert, item), { stage: "constraint" });
  }), { stage: "transaction" });
  await assert.rejects(db.write(async tx => {
    await tx.query(insert, item);
    throw new Error("abort");
  }), /abort/);
  await assert.rejects(db.write(tx => { void tx.query(insert, item); }), /unfinished/);
  await assert.rejects(db.write(async tx => {
    await tx.query(insert, item);
    await assert.rejects(tx.query("RETURN $x", { x: Infinity }), RangeError);
  }), { stage: "transaction" });
  assert.deepEqual((await db.query(all)).rows, []);
});

test("transaction handles cannot escape or overlap", async t => {
  const db = await memory(t);
  let saved!: Transaction;
  await db.read(async tx => {
    saved = tx;
    await assert.rejects(db.query("RETURN 1"), { stage: "transaction" });
    await assert.rejects(db.close(), /busy/);
    assert.deepEqual((await tx.query("RETURN 1")).rows, [[1]]);
  });
  await assert.rejects(saved.query("RETURN 2"), /inactive/);
  await assert.rejects(db.write(async tx => {
    const first = tx.query(ddl);
    await assert.rejects(tx.query(ddl), /busy/);
    await first;
  }), /rollback/);
  await db.write(tx => tx.query(ddl));
});

test("invalid parameters and oversized requests leave the connection usable", async t => {
  const db = await memory(t);
  for (const n of [NaN, Infinity, 2 ** 53, 2n ** 63n, -(2n ** 63n) - 1n]) {
    await assert.rejects(db.query("RETURN $n", { n }), RangeError);
  }
  await assert.rejects(db.query("RETURN 1", {}, 0), RangeError);
  await assert.rejects(db.query("RETURN $x", { x: "a".repeat(4194304) }), RangeError);
  await assert.rejects(db.call("foo.bar() RETURN *; DELETE x"), TypeError);
  assert.deepEqual((await db.query("RETURN 1")).rows, [[1]]);
});

test("analysis reads the current transaction snapshot and accepts parameters", async t => {
  const db = await memory(t);
  await db.write(async tx => {
    await tx.query(ddl);
    await tx.query(insert, { id: 1, name: "树冠覆盖" });
    const hits = await tx.call("rag.search", { query: "树冠" });
    assert.equal(hits.rows.length, 1);
    assert.equal(hits.rows[0][hits.columns.indexOf("snippet")], "树冠覆盖");
  });
  const list = await db.call("pavo.procedures", undefined, 2);
  assert.ok(list.rows.some(row => row[0] === "algo.pagerank"));
  assert.equal((await db.call("algo.pagerank", { topK: 1 })).rows.length, 1);
  await assert.rejects(db.call("algo.nonexistent"), { stage: "bind" });
});

test("missing executable is a transport error", async t => {
  await assert.rejects(Session.open({ runner: join(await temp(t), "missing") }), { stage: "transport" });
});

async function faultRunner(t: TestContext, mode: "stall" | "malformed" | "commit") {
  const source = fileURLToPath(new URL("../acceptance/fixtures/fault_runner.rs", import.meta.url));
  const base = join(await temp(t), mode);
  const path = base + suffix;
  execFileSync("rustc", ["--edition=2024", source, "-o", path], {
    cwd: fileURLToPath(new URL("../../", import.meta.url)), timeout: 60000, windowsHide: true,
  });
  return { path, base };
}

test("a stalled child is terminated", async t => {
  const { path, base } = await faultRunner(t, "stall");
  await assert.rejects(Session.open({ runner: path, timeoutMs: 1500 }), { stage: "timeout" });
  assert.equal(await readFile(base + ".lock", "utf8"), "ready");
  execFileSync(path, ["--probe"], { timeout: 3000, windowsHide: true });
});

test("a response with the wrong id is rejected", async t => {
  const { path, base } = await faultRunner(t, "malformed");
  await assert.rejects(Session.open({ runner: path, timeoutMs: 5000 }), { stage: "transport" });
  assert.equal(await readFile(base + ".seen", "utf8"), "open");
});

test("lost commit acknowledgements retire the session", async t => {
  const { path, base } = await faultRunner(t, "commit");
  const db = await Session.open({ runner: path });
  t.after(() => db.close());
  await assert.rejects(db.write(() => 1), { stage: "transport", commitUnknown: true });
  assert.equal(await readFile(base + ".seen", "utf8"), "commit");
  await assert.rejects(db.query("RETURN 1"), /closed/);
});
