import assert from "node:assert/strict";
import cp, { type ChildProcess, type SpawnOptions } from "node:child_process";
import { syncBuiltinESMExports } from "node:module";
import test, { type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { DiskSession, Session } from "./pavodb.ts";

// Use real pipes and a scripted peer, without a test mode in the CLI or SDK.
const peerSource = `
const lines = require("node:readline").createInterface({input: process.stdin});
lines.on("line", line => {
  const {op} = JSON.parse(line);
  if (op === "info") console.log('{"type":"done","revision":0}');
  else if (op === "set") {
    if (process.argv[1] === "null") process.exit(0);
    console.log(process.argv[1]);
  } else process.exit(1);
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
    if (stage === "storage") console.log(JSON.stringify({id: req.id, ok: false, stage, error: "write failed"}));
    return;
  }
  console.log(JSON.stringify({id: req.id, ok: true, columns: [], rows: [], more: false,
    inTransaction: req.op === "begin"}));
});
`;
const storage = { type: "error", code: "storage", message: "write failed" };
const updates = [{ key: 1, value: 20 }];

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

function peer(t: TestContext, reply: object | null) {
  // The path is used only for the SDK's ordinary file preflight.
  return openPeer(t, peerSource, reply, () => DiskSession.open({
    cli: process.execPath, path: fileURLToPath(import.meta.url), write: true, timeoutMs: 5000,
  }));
}

test("storage errors and lost commit replies are uncertain only for a writer", async t => {
  for (const readOnly of [true, false]) {
    for (const stage of ["transport", "timeout", "storage"]) {
      const { db, proc } = await openPeer(t, commitSource, { readOnly, stage },
        () => Session.open({ runner: process.execPath, timeoutMs: 1500 }));
      const detail = stage === "storage" ? "write failed" : "commit failed.";
      const hint = readOnly ? "" : " Check persisted data before retrying.";
      await assert.rejects(readOnly ? db.read(() => 1) : db.write(() => 1), {
        stage, commitUnknown: !readOnly,
        message: `${stage}: ${detail}${hint}`,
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

test("lost or malformed write replies leave the commit uncertain", async t => {
  for (const reply of [null, { ...storage, commitUnknown: 0 }, { ...storage, commitUnknown: "false" },
    { type: "done", revision: 1 },
    { type: "done", revision: 1, changed: true, encodedBytes: 32 },
    { type: "done", revision: 1, changed: 1, encodedBytes: 0 },
    { type: "batch", columns: [], rows: [] }]) {
    const { db } = await peer(t, reply);
    await assert.rejects(db.set("V", "score", updates), { stage: "transport", commitUnknown: true });
    await assert.rejects(db.info(), /closed/);
  }
});
