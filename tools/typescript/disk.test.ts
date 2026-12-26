import assert from "node:assert/strict";
import cp, { type ChildProcess, type SpawnOptions } from "node:child_process";
import { syncBuiltinESMExports } from "node:module";
import test, { type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { DiskSession } from "./pavodb.ts";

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
const storage = { type: "error", code: "storage", message: "write failed" };
const updates = [{ key: 1, value: 20 }];

async function peer(t: TestContext, reply: object | null) {
  const spawn = cp.spawn;
  let proc!: ChildProcess;
  const mock = t.mock.method(cp, "spawn", (_cli: string, args: string[], opts: SpawnOptions) => {
    assert.equal(args[0], "--disk-session");
    proc = spawn(process.execPath, ["-e", peerSource, JSON.stringify(reply)], opts);
    return proc;
  });
  syncBuiltinESMExports();
  try {
    // The path is used only for the SDK's ordinary file preflight.
    const db = await DiskSession.open({
      cli: process.execPath, path: fileURLToPath(import.meta.url), write: true, timeoutMs: 5000,
    });
    t.after(() => db.close());
    return { db, proc };
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
}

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
