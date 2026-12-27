import assert from "node:assert/strict";
import cp, { type ChildProcess, type SpawnOptions } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { DiskSession, Session, type DiskOptions } from "./pavodb.ts";

// Use real pipes and a scripted peer, without a test mode in the CLI or SDK.
const peerSource = `
const {script, eof} = JSON.parse(process.argv[1]);
const lines = require("node:readline").createInterface({input: process.stdin});
if (eof) lines.once("close", () => setTimeout(() => process.exit(eof.code ?? 0), eof.delay ?? 0));
lines.on("line", line => {
  const {op} = JSON.parse(line);
  if (op === "info" && script?.[0]?.[0] !== "info") return console.log('{"type":"done","revision":0}');
  let reply = script;
  if (Array.isArray(script)) {
    const [expected, frame] = script.shift();
    if (op !== expected) process.exit(1);
    reply = frame;
  } else if (op !== "set") process.exit(1);
  if (reply === "wait") return;
  if (reply === "fail") process.exit(7);
  if (reply === null) process.exit(0);
  const {exitAfter, repeat, padTo, raw, ...frame} = reply;
  if (repeat) frame.rows = Array(repeat).fill(frame.rows[0]);
  const body = raw ?? JSON.stringify(frame);
  const pad = padTo ? " ".repeat(padTo - Buffer.byteLength(body)) : "";
  process.stdout.write(body + pad + "\\n", () => { if (exitAfter) process.exit(0); });
});
`;
const commitSource = `
const {readOnly, stage} = JSON.parse(process.argv[1]);
const lines = require("node:readline").createInterface({input: process.stdin});
const expected = ["open", "begin", "commit", "close"];
lines.on("line", line => {
  const req = JSON.parse(line);
  if (req.op !== expected.shift() || (req.op === "begin" && req.readOnly !== readOnly)) process.exit(1);
  if (req.op === "commit") {
    if (stage === "transport") process.exit(0);
    if (stage === "duplicate") console.log('{"ok":false,"ok":true,"columns":[],"rows":[],"more":false,' +
      '"inTransaction":false,"id":' + req.id + '}');
    if (stage === "storage") console.log(JSON.stringify({id: req.id, ok: false, stage, error: "write failed"}));
    return;
  }
  console.log(JSON.stringify({id: req.id, ok: true, columns: [], rows: [], more: false,
    inTransaction: req.op === "begin"}));
});
`;
const storage = { type: "error", code: "storage", message: "write failed" };
const updates = [{ key: 1, value: 20 }];
const done = { type: "done", revision: 0 };
const batch = { type: "batch", columns: ["id", "score"], rows: [[1, 2]] };
const empty = { ...batch, rows: [] };
const budget = { type: "error", code: "budget", message: "limit" };

async function openPeer<T extends Session | DiskSession>(
  t: TestContext, source: string, arg: object | null, open: () => Promise<T>,
) {
  const spawn = cp.spawn;
  let proc!: ChildProcess;
  const mock = t.mock.method(cp, "spawn", (_cli: string, args: string[], opts: SpawnOptions) => {
    assert.equal(args[0], source === peerSource ? "--disk-session" : undefined);
    proc = spawn(process.execPath, ["-e", source, JSON.stringify(arg)], opts);
    return proc;
  });
  syncBuiltinESMExports();
  try {
    const db = await open();
    t.after(() => db.close());
    return { db, proc };
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
}

function peer(t: TestContext, reply: object | null,
              options: Pick<DiskOptions, "profileOpen" | "statementCache" | "timeoutMs"> = {},
              eof?: { delay?: number; code?: number }) {
  // The path is used only for the SDK's ordinary file preflight.
  return openPeer(t, peerSource, {script: reply, eof}, () => DiskSession.open({
    cli: process.execPath, path: fileURLToPath(import.meta.url), write: true, timeoutMs: 5000, ...options,
  }));
}

test("disk close shares a slow EOF shutdown after a confirmed write", async t => {
  const receipt = { ...done, revision: 1, changed: 1, encodedBytes: 2 };
  const { db, proc } = await peer(t, receipt, {}, { delay: 2200 });
  await db.set("V", "score", updates);
  const closing = db.close();
  assert.equal(db.close(), closing);
  const closed = { stage: "transport", commitUnknown: false, message: /closed/ };
  await assert.rejects(db.info(), closed);
  await assert.rejects(db.query("q"), closed);
  await assert.rejects(db.set("V", "score", updates), closed);
  await closing;
  assert.equal(proc.exitCode, 0);
  assert.equal(proc.killed, false);
  await db.close();
});

test("disk close times out and reaps the peer without invalidating a write receipt", async t => {
  const receipt = { ...done, revision: 1, changed: 1, encodedBytes: 2 };
  const { db, proc } = await peer(t, receipt, { timeoutMs: 1500 }, { delay: 1900 });
  await db.set("V", "score", updates);
  const closing = db.close();
  assert.equal(db.close(), closing);
  await assert.rejects(closing, { stage: "timeout", commitUnknown: false });
  assert.ok(proc.killed && (proc.exitCode !== null || proc.signalCode !== null));
  await db.close();
});

test("disk close reports a failed EOF exit or an already lost idle child once", async t => {
  const failed = { stage: "transport", commitUnknown: false };
  const { db, proc } = await peer(t, [], {}, { code: 7 });
  await assert.rejects(db.close(), failed);
  assert.equal(proc.exitCode, 7);
  await db.close();
  const idle = await peer(t, []);
  const exited = once(idle.proc, "close", { signal: AbortSignal.timeout(5000) });
  idle.proc.kill("SIGKILL");
  await exited;
  await assert.rejects(idle.db.close(), failed);
  await idle.db.close();
});

test("busy disk close aborts an outstanding write and a suspended page", async t => {
  const { db, proc } = await peer(t, [["set", "wait"]]);
  const pending = assert.rejects(db.set("V", "score", updates), { stage: "transport", commitUnknown: true });
  const closing = db.close();
  await assert.rejects(db.info(), { stage: "transport", commitUnknown: false });
  await closing;
  await pending;
  assert.ok(proc.killed);
  await db.close();
  const read = await peer(t, [["query", batch]]);
  const pages = read.db.pages("q");
  await pages.next();
  await read.db.close();
  await pages.return(undefined);
  assert.ok(read.proc.killed);
});

test("disk cleanup preserves opening and uncertain write errors on failed exit", async t => {
  const eof = { code: 7 };
  await assert.rejects(peer(t, [["info", budget]], {}, eof), { stage: "budget", commitUnknown: false });
  const { db, proc } = await peer(t, { ...storage, commitUnknown: true }, {}, eof);
  await assert.rejects(db.set("V", "score", updates), { stage: "storage", commitUnknown: true });
  assert.equal(proc.exitCode, 7);
  await db.close();
  // An exchange that already reported the lost child must not fail again in finally.
  const lost = await peer(t, [["query", "fail"]]);
  await assert.rejects(lost.db.query("q"), { stage: "transport", commitUnknown: false });
  assert.equal(lost.proc.exitCode, 7);
  await lost.db.close();
});

test("storage errors and lost commit replies are uncertain only for a writer", async t => {
  for (const readOnly of [true, false]) {
    for (const stage of ["transport", "timeout", "storage", "duplicate"]) {
      const { db, proc } = await openPeer(t, commitSource, { readOnly, stage },
        () => Session.open({ runner: process.execPath, timeoutMs: 1500 }));
      const detail = stage === "storage" ? "write failed" : "commit failed.";
      const hint = readOnly ? "" : " Check persisted data before retrying.";
      const expected = stage === "duplicate" ? "transport" : stage;
      await assert.rejects(readOnly ? db.read(() => 1) : db.write(() => 1), {
        stage: expected, commitUnknown: !readOnly,
        message: `${expected}: ${detail}${hint}`,
      });
      if (stage === "transport") assert.equal(proc.exitCode, 0);
      await assert.rejects(db.query("RETURN 1"), /closed/);
    }
  }
});

test("a protected import receipt is rejected before the write can commit", async t => {
  const suffix = process.platform === "win32" ? ".exe" : "";
  const runner = process.env.PAVO_RUNNER ?? fileURLToPath(
    new URL("../../target/debug/pavo-runner" + suffix, import.meta.url),
  );
  const db = await Session.open({ runner });
  t.after(() => db.close());
  let completed = false;
  await assert.rejects(db.write(async tx => {
    await tx.query("CREATE NODE TABLE PavoImportV1(ticket STRING PRIMARY KEY,digest STRING)");
    await tx.query("CREATE (:PavoImportV1 {ticket:'format',digest:'pavodb/import/v1'})");
    completed = true;
  }), { stage: "import", commitUnknown: false });
  assert.equal(completed, true);
  await assert.rejects(db.query("RETURN 1"), /closed/);
});

test("unknown or legacy storage write errors close the peer cleanly", async t => {
  for (const reply of [{ ...storage, commitUnknown: true }, storage]) {
    const { db, proc } = await peer(t, reply);
    await assert.rejects(db.set("V", "score", updates),
      { stage: "storage", commitUnknown: true, message: /Reopen/ });
    assert.equal(proc.exitCode, 0);
    await assert.rejects(db.info(), /closed/);
  }
});

test("precommit rejections keep the session usable", async t => {
  for (const reply of [{ ...storage, commitUnknown: false }, { ...storage, code: "transaction" }]) {
    const { db } = await peer(t, reply);
    await assert.rejects(db.set("V", "score", updates), { stage: reply.code, commitUnknown: false });
    assert.equal((await db.info()).revision, 0);
  }
});

test("invalid batches never return a merged result", async t => {
  for (const frames of [[done], [{ ...batch, columns: [], rows: [] }], [{ ...batch, repeat: 2 }],
    [batch, { ...batch, columns: ["score", "id"] }], [batch, empty], [empty, batch],
    [batch, { ...done, revision: 1 }], [batch, null]]) {
    const script = [["query", frames[0]], ...[...frames.slice(1), done].map(f => ["next", f])];
    const { db, proc } = await peer(t, script);
    await assert.rejects(db.query("q", {}, { pageSize: 1 }), { stage: "transport", commitUnknown: false });
    assert.ok(proc.exitCode !== null || proc.signalCode !== null);
    await assert.rejects(db.info(), /closed/);
  }
});

test("nested response keys are unique per object after unescaping", async t => {
  const doc = { "": "\\", 'key:[]"{\\': ['图:"', "\\\\", { k: 1 }, { k: 2 }] };
  const good = { ...batch, columns: ["doc"], rows: [[doc]] };
  const bad = { raw: String.raw`{"type":"batch","columns":["doc"],"rows":[[{"k":1,"\u006b":2}]]}` };
  const { db } = await peer(t, [["query", good], ["next", done], ["query", bad], ["next", done]]);
  assert.deepEqual((await db.query("q")).rows, [[doc]]);
  await assert.rejects(db.query("q"), { stage: "transport", commitUnknown: false });
  await assert.rejects(db.info(), /closed/);
});

test("non-finite numbers and byte order marks invalidate a response", async t => {
  for (const number of ["NaN", "Infinity", "-Infinity", "1e999", "-1e999", "bom"]) {
    const bom = number === "bom";
    const raw = (bom ? "\ufeff" : "") + '{"type":"batch","columns":["x"],"rows":[[' +
      (bom ? "1" : number) + "]]}";
    const { db } = await peer(t, [["query", { raw }], ["next", done]]);
    await assert.rejects(db.query("q"), { stage: "transport", commitUnknown: false });
    await assert.rejects(db.info(), /closed/);
  }
});

test("cancellation needs an acknowledgment even if the peer has already exited", async t => {
  for (const reply of [done, budget, null, "exit"]) {
    const exitAfter = reply === "exit";
    const { db, proc } = await peer(t, [["query", { ...batch, exitAfter }], ["cancel", reply]]);
    const exited = exitAfter ? once(proc, "close", { signal: AbortSignal.timeout(5000) }) : undefined;
    let delivered = false;
    await assert.rejects(async () => {
      for await (const page of db.pages("q")) {
        assert.deepEqual(page.rows, batch.rows);
        delivered = true;
        if (exited) await exited;
        break;
      }
    }, { stage: "transport", commitUnknown: false });
    assert.ok(delivered);
    assert.ok(proc.exitCode !== null || proc.signalCode !== null);
    await assert.rejects(db.info(), /closed/);
  }
});

test("valid cancellation and late budget errors keep the session usable", async t => {
  const cancel = { type: "error", code: "cancelled", message: "cancelled" };
  const { db } = await peer(t, [["query", batch], ["cancel", cancel],
    ["query", batch], ["next", budget], ["query", empty], ["next", done]]);
  for await (const page of db.pages("q")) {
    assert.deepEqual(page.rows, batch.rows);
    break;
  }
  await assert.rejects(db.query("q"), { stage: "budget" });
  assert.deepEqual(await db.query("empty"), { columns: batch.columns, rows: [] });
});

test("pages isolate mutable headers and merge large batches in order", async t => {
  const full = { ...batch, columns: ["x", "x"], rows: [[null, 1]], repeat: 4096 };
  const plan = { ...batch, columns: ["operator", "detail", "estimatedReads"],
    rows: [["Scan", "", 1]], repeat: 150000 };
  const { db } = await peer(t, [["query", batch], ["next", batch], ["next", done],
    ["query", full], ["next", { ...full, rows: [[2, 3]] }], ["next", done],
    ["explain", plan], ["next", done],
    ["explain", { ...plan, repeat: 1 }], ["next", { ...plan, repeat: 1 }], ["next", done]]);
  let count = 0;
  for await (const page of db.pages("q", {}, { pageSize: 1 })) {
    assert.deepEqual(page.columns, batch.columns);
    page.columns.reverse();
    page.rows.length = 0;
    count++;
  }
  assert.equal(count, 2);
  const result = await db.query("big", {}, { pageSize: 4096 });
  assert.deepEqual(result.columns, full.columns);
  assert.deepEqual(result.rows, Array(4096).fill([null, 1]).concat(Array(4096).fill([2, 3])));
  // A single explain response has a byte limit but no query batchRows limit.
  const large = await db.query("plan", {}, { pageSize: 1, explain: true });
  assert.equal(large.rows.length, plan.repeat);
  assert.deepEqual(large.rows.at(-1), plan.rows[0]);
  await assert.rejects(db.query("plan", {}, { explain: true }), { stage: "transport" });
  await assert.rejects(db.info(), /closed/);
});

test("withPinned reads the old revision and promptly releases it on the real CLI", async () => {
  const suffix = process.platform === "win32" ? ".exe" : "";
  const cli = process.env.PAVO_CLI ?? fileURLToPath(new URL("../../target/debug/pavo" + suffix, import.meta.url));
  const dir = await mkdtemp(join(tmpdir(), "pavodb-pin-"));
  const path = join(dir, "graph.pavo");
  try {
    cp.execFileSync(cli, ["--create", "--script", "--atomic", path], {
      input: "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64);\nCREATE (:V {id:1,score:10});\n",
      windowsHide: true, timeout: 30000,
    });
    const db = await DiskSession.open({ cli, path, write: true });
    const query = "MATCH (v:V {id:1}) RETURN v.score AS score";
    try {
      const old = await db.withPinned(async revision => {
        assert.equal(revision, 0);
        await db.set("V", "score", updates);
        assert.equal((await db.info()).pinnedRevision, 0);
        assert.deepEqual((await db.query(query)).rows, [[20]]);
        return (await db.query(query, {}, { pinned: true })).rows;
      });
      assert.deepEqual(old, [[10]]);
      assert.equal((await db.info()).pinnedRevision, null);
      const failure = new Error("consumer failed");
      await assert.rejects(db.withPinned(async () => {
        for await (const _ of db.pages(query, {}, { pinned: true })) throw failure;
      }), error => error === failure);
      assert.equal((await db.info()).pinnedRevision, null);
      assert.equal(await db.withPinned(revision => revision), 1);
    } finally { await db.close(); }
  } finally { await rm(dir, { recursive: true, force: true, maxRetries: 8, retryDelay: 80 }); }
});

test("only an acquired scope owns its snapshot", async t => {
  const { db } = await peer(t, [["pin", budget], ["pin", done], ["info", { ...done, pinnedRevision: 0 }],
    ["unpin", done], ["pin", done], ["unpin", done]]);
  await assert.rejects(db.withPinned(() => assert.fail()), { stage: "budget" });
  await db.pin();
  const blocked = { stage: "transaction" };
  await assert.rejects(db.withPinned(() => assert.fail()), blocked);
  assert.equal((await db.info()).pinnedRevision, 0);
  await db.unpin();
  const scope = db.withPinned(async revision => {
    await assert.rejects(db.withPinned(() => assert.fail()), blocked);
    await assert.rejects(db.pin(), blocked);
    await assert.rejects(db.unpin(), blocked);
    return revision;
  });
  await assert.rejects(db.unpin(), blocked);
  assert.equal(await scope, 0);
});

test("failed snapshot release closes the peer without masking a callback failure", async t => {
  for (const fail of [false, true]) {
    const { db, proc } = await peer(t, [["pin", done], ["unpin", budget]]);
    const original = new Error("consumer");
    const scope = db.withPinned(() => {
      if (fail) throw original;
      return 1;
    });
    if (fail) await assert.rejects(scope, error => error === original);
    else await assert.rejects(scope, { stage: "budget" });
    assert.equal(proc.exitCode, 0);
    await assert.rejects(db.info(), /closed/);
  }
});

test("scope cleanup preserves uncertain writes and errors after explicit close", async t => {
  for (const reply of [null, { ...storage, commitUnknown: true }]) {
    const { db, proc } = await peer(t, [["pin", done], ["set", reply]]);
    await assert.rejects(db.withPinned(() => db.set("V", "score", updates)),
      { stage: reply ? "storage" : "transport", commitUnknown: true });
    assert.equal(proc.exitCode, 0);
    await assert.rejects(db.withPinned(() => 1), { stage: "transport", message: /closed/ });
    await assert.rejects(db.info(), /closed/);
  }
  const { db } = await peer(t, [["pin", done]]);
  const original = new Error("closed");
  await assert.rejects(db.withPinned(async () => {
    await db.close();
    throw original;
  }), error => error === original);
});

test("a retired connection cannot report successful snapshot cleanup", async t => {
  const { db } = await peer(t, [["pin", done], ["set", null]]);
  await assert.rejects(db.withPinned(async () => {
    await assert.rejects(db.set("V", "score", updates), { commitUnknown: true });
    return "lost receipt";
  }), { stage: "transport", message: /closed/ });
});

test("info checks an optional pinned revision against the locally acquired one", async t => {
  await assert.rejects(peer(t, [["info", { ...done, pinnedRevision: 0 }]]), { stage: "transport" });
  for (const pinnedRevision of [null, false, "0", 1]) {
    const { db } = await peer(t, [["pin", done], ["info", done], ["info", { ...done, pinnedRevision }]]);
    await assert.rejects(db.withPinned(async () => {
      assert.equal((await db.info()).pinnedRevision, undefined);
      await db.info();
    }), { stage: "transport" });
    await assert.rejects(db.info(), /closed/);
  }
});

test("final revision matches the requested snapshot after a write and a no-op", async t => {
  const current = { ...done, revision: 1 };
  const { db } = await peer(t, [["pin", done], ["set", { ...current, changed: 1, encodedBytes: 32 }],
    ["set", { ...current, changed: 0, encodedBytes: 0 }],
    ["query", batch], ["next", done], ["query", batch], ["next", current],
    ["query", batch], ["next", current]]);
  await db.pin();
  await db.set("V", "score", updates);
  await db.set("V", "score", updates);
  assert.deepEqual((await db.query("q", {}, { pinned: true })).rows, batch.rows);
  assert.deepEqual((await db.query("q")).rows, batch.rows);
  await assert.rejects(db.query("q", {}, { pinned: true }), { stage: "transport", commitUnknown: false });
  await assert.rejects(db.info(), /closed/);
});

const step = { operator: "NodeScan", detail: "V", estimatedReads: 2, calls: 1,
  actualReads: 1, nodeRecords: 1, edgeRecords: 0 };
const profile = { complete: true, operators: [step], rows: 1, matchedRows: 1, batches: 1,
  steps: 5, bytes: 49, timing: null };
const timing = { firstRowNs: 1, lastRowNs: 2, consumerNs: 3, elapsedNs: 5 };
const cancelled = { type: "error", code: "cancelled", message: "cancelled" };

test("disk frame limits exclude LF and count UTF-8 bytes", async t => {
  const mib = 1024 * 1024;
  const req = { op: "profile", query: "图", params: {}, batchRows: 256, pinned: false, timing: false };
  const query = req.query + "x".repeat(mib - Buffer.byteLength(JSON.stringify(req)));
  const exact = { ...done, profile, padTo: 16 * mib };
  const { db } = await peer(t, [["profile", batch], ["next", exact],
    ["profile", batch], ["next", { ...exact, padTo: 16 * mib + 1 }]]);
  await assert.rejects(db.profile(query + "x"), /exceeds 1 MiB/);
  assert.deepEqual((await db.profile(query)).profile, profile);
  const observed: unknown[] = [];
  await assert.rejects(db.query("q", {}, { onProfile: (...args) => observed.push(args) }), { stage: "transport" });
  assert.deepEqual(observed, []);
  await assert.rejects(db.info(), /closed/);
});

test("conflicting replies never invoke a profile callback", async t => {
  const success = { ...done, profile };
  const partial = { ...profile, complete: false };
  const repeated = JSON.stringify(success).replace('"actualReads":', String.raw`"\u0061ctualReads":0,"actualReads":`);
  for (const [page, reply] of [
    [batch, { raw: repeated }],
    [batch, { ...success, code: "budget", message: "limit" }],
    [batch, { ...success, changed: 0, encodedBytes: 0 }],
    [batch, { ...success, rows: [] }],
    [batch, { ...success, complete: false }],
    [batch, { ...budget, revision: 0, profile: partial }],
    [{ ...batch, error: "failed" }, success],
  ]) {
    const { db } = await peer(t, [["profile", page], ["next", reply]]);
    const observed: unknown[] = [];
    await assert.rejects(db.query("q", {}, { onProfile: (...args) => observed.push(args) }),
      { stage: "transport", commitUnknown: false });
    assert.deepEqual(observed, []);
    await assert.rejects(db.info(), /closed/);
  }
});

test("profiled cancellation, success and failure belong to a single read each", async t => {
  const partial = { ...profile, complete: false, rows: 2, matchedRows: 2, batches: 2 };
  const timed = { ...profile, timing };
  const { db } = await peer(t, [["profile", batch], ["next", batch], ["cancel", { ...cancelled, profile: partial }],
    ["profile", batch], ["next", { ...done, profile: timed }],
    ["profile", batch], ["next", { ...budget, profile: partial }], ["query", empty], ["next", done]]);
  const observed: unknown[] = [];
  let pages = 0;
  for await (const page of db.pages("q", {}, { pageSize: 1, onProfile: (...args) => observed.push(args) })) {
    assert.deepEqual(observed, []);
    page.rows.length = 0;
    page.columns.reverse();
    if (++pages === 2) break;
  }
  assert.deepEqual(observed, [[partial, null]]);
  assert.deepEqual(await db.profile("q", {}, { timing: true }),
    { columns: batch.columns, rows: batch.rows, revision: 0, profile: timed });
  // A callback for the next page exceeds the transport frame limit.
  await assert.rejects(db.profile("q", {}, { pageSize: 1 }), { stage: "budget", profile: partial });
  assert.deepEqual((await db.query("empty")).rows, []);
});

test("inconsistent profile completions cannot publish a result", async t => {
  const invalid = [{ complete: false }, { rows: true }, { batches: 2 }, { bytes: -1 },
    { steps: 6 }, { bytes: 50 }, { operators: [] }, { operators: [{ ...step, calls: null }] },
    { timing: { ...timing, firstRowNs: 3 } }, { timing: { ...timing, consumerNs: 6 } }];
  for (const reply of [done, { ...done, revision: 1, profile },
    ...invalid.map(edits => ({ ...done, profile: { ...profile, ...edits } }))]) {
    const { db } = await peer(t, [["profile", batch], ["next", reply]]);
    const timed = "profile" in reply && !!reply.profile.timing;
    await assert.rejects(db.profile("q", {}, { timing: timed, steps: 5, bytes: 49 }),
      { stage: "transport", commitUnknown: false });
    await assert.rejects(db.info(), /closed/);
  }
});

test("malformed cancellation cannot publish a successful report", async t => {
  for (const reply of [cancelled, { ...cancelled, profile },
    { ...cancelled, profile: { ...profile, complete: false, rows: 0 } }]) {
    const { db } = await peer(t, [["profile", batch], ["cancel", reply]]);
    const observed: unknown[] = [];
    await assert.rejects(async () => {
      for await (const _ of db.pages("q", {}, { onProfile: (...args) => observed.push(args) })) break;
    }, { stage: "transport" });
    assert.deepEqual(observed, []);
  }
});

test("opening audit counts and durations must agree", async t => {
  const audit = { nodes: 1, edges: 1, primaryKeys: 1, propertyKeys: 0, outgoingKeys: 1, incomingKeys: 1,
    endpointChecks: 1, endpointHits: 1, denseEdges: 1, wideEdges: 0, packedEdges: 0, directEdges: 0,
    nodePassNs: 1, edgePassNs: 2, finishNs: 3, auditNs: 6, openNs: 8 };
  const info = { ...done, nodes: 1, edges: 1, audits: 1, propertyIndexes: [], openAudit: audit };
  for (const edits of [{ incomingKeys: 0 }, { wideEdges: 1 }, { endpointHits: 2 },
    { finishNs: 4 }, { openNs: 5 }, { propertyKeys: true }]) {
    await assert.rejects(peer(t, [["info", { ...info, openAudit: { ...audit, ...edits } }]], { profileOpen: true }),
      { stage: "transport" });
  }
  const changed = { ...info, openAudit: { ...audit, openNs: 9 } };
  const { db } = await peer(t, [["info", info], ["info", info], ["info", info], ["info", changed]], { profileOpen: true });
  (await db.info()).openAudit!.openNs = 9;
  assert.deepEqual((await db.info()).openAudit, audit);
  await assert.rejects(db.info(), { stage: "transport" });
  await assert.rejects(db.info(), /closed/);
});

const emptyCache = { entries: 0, bytes: 0, maxEntries: 2, maxBytes: 128,
  hits: 0, misses: 0, evictions: 0, skipped: 0 };
const cached = { statementCache: true };

test("statement caching requires opt-in and a fresh cache", async t => {
  await assert.rejects(peer(t, [], { statementCache: 1 as unknown as boolean }), /invalid statementCache/);
  const info = { ...done, statementCache: emptyCache };
  await assert.rejects(peer(t, [["info", info]]), { stage: "transport" });
  for (const frame of [done, { ...done, statementCache: { ...emptyCache, misses: 1 } }]) {
    await assert.rejects(peer(t, [["info", frame]], cached), { stage: "transport" });
  }
});

test("statement cache counters are bounded and independent of returned frames", async t => {
  const first = ["info", { ...done, statementCache: emptyCache }];
  const stats = { ...emptyCache, entries: 1, bytes: 63, misses: 1 };
  const warm = ["info", { ...done, statementCache: stats }];
  for (const edits of [{ entries: 3, misses: 3 }, { bytes: 129 }, { bytes: 0 }, { hits: true },
    { misses: 2 ** 53 }, { skipped: 1 }, { evictions: -1 }, { maxBytes: 129 },
    { entries: 0, bytes: 0, misses: 0 }]) {
    const last = ["info", { ...done, statementCache: { ...stats, ...edits } }];
    const { db } = await peer(t, [first, ["query", batch], ["next", done], warm, warm, last], cached);
    await db.query("q");
    (await db.info()).statementCache!.misses++;
    assert.deepEqual((await db.info()).statementCache, stats);
    await assert.rejects(db.info(), { stage: "transport" });
    await assert.rejects(db.info(), /closed/);
  }
});

test("lost or malformed write replies leave the commit uncertain", async t => {
  for (const reply of [null, { ...storage, commitUnknown: 0 }, { ...storage, commitUnknown: "false" },
    { raw: '{"type":"error","type":"done","revision":1,"changed":1,"encodedBytes":32}' },
    { raw: '{"type":"error","code":"storage","message":"failed",' +
      String.raw`"commitUnknown":true,"commit\u0055nknown":false}` },
    { ...storage, changed: 0, commitUnknown: false },
    { ...done, changed: 0, encodedBytes: 0, statementCache: emptyCache },
    { ...done, revision: 1, changed: 1, encodedBytes: 32, code: "storage" },
    { type: "done", revision: 1 },
    { type: "done", revision: 1, changed: true, encodedBytes: 32 },
    { type: "done", revision: 1, changed: 1, encodedBytes: 0 },
    { type: "done", revision: 1, changed: 2, encodedBytes: 64 },
    { type: "done", revision: 0, changed: 1, encodedBytes: 32 },
    { type: "done", revision: 1, changed: 0, encodedBytes: 0 },
    { type: "batch", columns: [], rows: [] }]) {
    const { db } = await peer(t, reply);
    await assert.rejects(db.set("V", "score", updates), { stage: "transport", commitUnknown: true });
    await assert.rejects(db.info(), /closed/);
  }
});
