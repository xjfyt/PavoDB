import assert from "node:assert/strict";
import cp, { type ExecFileException, type ExecFileOptionsWithBufferEncoding } from "node:child_process";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { previewImportSeries } from "./pavodb.ts";

const suffix = process.platform === "win32" ? ".exe" : "";
const cli = process.env.PAVO_CLI ?? fileURLToPath(new URL("../../target/debug/pavo" + suffix, import.meta.url));
const first = {sequence: 1, nodes: [{label: "V", properties: {id: 1}}], edges: []};
const second = {sequence: 2, nodes: [], edges: [{label: "E", source: ["V", 1], target: ["V", 1], properties: {}}]};

async function fixture(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "pavo preview "));
  t.after(() => rm(dir, {recursive: true, force: true, maxRetries: 8, retryDelay: 80}));
  return {db: join(dir, "test.pavo"), input: join(dir, "series.json")};
}

test("series preview projects earlier batches, keeps rejection and retry, and never writes", async t => {
  const {db, input} = await fixture(t);
  await writeFile(input, JSON.stringify({batches: [first, first, second]}));
  await assert.rejects(previewImportSeries(db, "crm", input, {cli}), {code: "ENOENT"});
  await assert.rejects(stat(db), {code: "ENOENT"});
  cp.execFileSync(cli, ["--create", "--script", "--atomic", db], {
    input: "CREATE NODE TABLE V(id INT64 PRIMARY KEY); CREATE REL TABLE E(FROM V TO V);", windowsHide: true,
  });
  const before = await readFile(db);
  const ok = await previewImportSeries(db, "crm", input, {
    cli, maxGraphBytes: 2 ** 32, maxOpenRecords: 100, querySteps: 100_000n, queryBytes: 1 << 24,
  });
  assert.deepEqual(ok.batches.map(b => [b.status, b.inserted, b.projectedPosition]),
    [["ready", 1, 1], ["duplicate", 0, 1], ["ready", 1, 2]]);
  const series = JSON.stringify({batches: [first, {...first, sequence: "MAX"},
    {...second, edges: [{...second.edges[0], target: ["V", 2]}]}, second]}).replace('"MAX"', "18446744073709551615");
  await writeFile(input, series);
  const result = await previewImportSeries(db, "crm", input, {cli});
  assert.equal(result.position, 0);
  assert.equal(result.projectedPosition, 2);
  assert.equal(result.batches[1].sequence, 0xffff_ffff_ffff_ffffn);
  assert.deepEqual(result.batches.map(b => b.status), ["ready", "rejected", "rejected", "ready"]);
  assert.equal(result.batches[2].rejections[0].row, 1);
  await assert.rejects(previewImportSeries(db, "crm", input, {cli, querySteps: 1}),
    {name: "PavoError", stage: "budget", commitUnknown: false});
  assert.deepEqual(await readFile(db), before);
  assert.equal(await readFile(input, "utf8"), series);
});

test("series preview accepts a multi-megabyte rejection report and checks limits", async t => {
  const {db, input} = await fixture(t);
  cp.execFileSync(cli, ["--create", db, "-c", "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"], {windowsHide: true});
  const batch = {...first, nodes: Array(4096).fill({label: "Missing", properties: {}})};
  await writeFile(input, JSON.stringify({batches: Array(16).fill(batch)}));
  const result = await previewImportSeries(db, "crm", input, {cli});
  assert.equal(result.batches[15].rejections[4095].row, 4096);
  for (const options of [{maxGraphBytes: 2 ** 32 + 1}, {maxOpenRecords: 2n ** 64n},
    {querySteps: 0}, {queryBytes: 2 ** 53}, {timeoutMs: 0}]) {
    await assert.rejects(previewImportSeries(db, "crm", input, {cli, ...options}), RangeError);
  }
});

test("series preview checks the report against the input and process outcome", async t => {
  const {db, input} = await fixture(t);
  await writeFile(db, "");
  // Only the result must contain integer tokens. Input properties may be DOUBLE.
  const batch = {...first, nodes: [{label: "V", properties: {id: 1, score: 0.25}}]};
  await writeFile(input, JSON.stringify({batches: [batch]}));
  const ready = {sequence: 1, status: "ready", position: 0, projectedPosition: 1,
    inserted: 1, updated: 0, unchanged: 0, rejections: []};
  const report = (...batches: object[]) => JSON.stringify({position: 0, projectedPosition: 1, batches}) + "\n";
  const good = report(ready);
  const rejected = "pavo: batch rejected\n";
  const exec = cp.execFile;
  let reply: [string, string, number] = [good, "", 0];
  const mock = t.mock.method(cp, "execFile", (_cmd: string, args: string[], opts: ExecFileOptionsWithBufferEncoding,
      callback: (error: ExecFileException | null, stdout: Buffer, stderr: Buffer) => void) => {
    assert.deepEqual(args, ["--import-series-preview", db, "--source", "crm", "--input", input]);
    if (reply[2] === -1) return exec(process.execPath, ["-e", "setTimeout(() => {}, 5000)"], opts, callback);
    return exec(process.execPath, ["-e", `const [out,err,code] = JSON.parse(process.argv[1]);
      process.stdout.write(out); process.stderr.write(err); process.exitCode = code;`, JSON.stringify(reply)], opts, callback);
  });
  syncBuiltinESMExports();
  t.after(() => { mock.mock.restore(); syncBuiltinESMExports(); });
  const preview = () => previewImportSeries(db, "crm", input, {cli});
  assert.equal((await preview()).projectedPosition, 1);
  reply = [good.replace('"updated":0', '"updated":-0'), "", 0];
  assert.equal((await preview()).batches[0].updated, 0);
  const error = {group: "node", row: 1, stage: "bind", message: "failed"};
  const bad = (...rejections: object[]) => JSON.stringify({position: 0, projectedPosition: 0,
    batches: [{...ready, inserted: 0, projectedPosition: 0, status: "rejected", rejections}]}) + "\r\n";
  reply = [bad(error), "pavo: batch rejected\r\n", 1];
  assert.equal((await preview()).batches[0].status, "rejected");
  for (reply of [
    [good, rejected, 1], [good, rejected + "extra", 1], [good, "", 2], [good, "extra", 0],
    [good + good, "", 0], [good.trim(), "", 0], [good.replace("{", '{"position":0,'), "", 0],
    [report(), "", 0], [report({...ready, sequence: 2}), "", 0], [report({...ready, inserted: 2}), "", 0],
    [good.replace('"inserted":1', '"inserted":0.99999999999999999'), "", 0],
    [good.replace('"updated":0', '"updated":1e-400'), "", 0],
    [good.replace('"sequence":1', '"sequence":1.00000000000000001'), "", 0],
    [good.replace('"projectedPosition":1', '"projectedPosition":1e0'), "", 0],
    [good.replace('"position":0', '"position":-1e-400'), "", 0],
    [good.replace('"unchanged":0', '"unchanged":-1'), "", 0],
    [bad(error).replace('"row":1', '"row":1.0'), rejected, 1],
    [report({...ready, projectedPosition: 2}), "", 0], [report({...ready, rejections: undefined}), "", 0],
    [report({...ready, extra: 0}), "", 0], [bad(error), "", 0], [bad(error, error), rejected, 1],
    [bad({...error, stage: "budget"}), rejected, 1], [bad({...error, row: 2}), rejected, 1],
  ] as [string, string, number][]) {
    await assert.rejects(preview(), {name: "PavoError", stage: "transport", commitUnknown: false});
  }
  reply = ["", "", -1];
  await assert.rejects(previewImportSeries(db, "crm", input, {cli, timeoutMs: 100}),
    {name: "PavoError", stage: "timeout", commitUnknown: false});

  const max = 2n ** 64n - 1n;
  const inputAt = (n: bigint) => JSON.stringify({batches: [batch]}).replace('"sequence":1', '"sequence":' + n);
  await writeFile(input, inputAt(max));
  reply = [good.replaceAll('"position":0', '"position":' + (max - 1n))
    .replaceAll('"projectedPosition":1', '"projectedPosition":' + max)
    .replace('"sequence":1', '"sequence":' + max), "", 0];
  const result = await preview();
  assert.deepEqual([result.position, result.projectedPosition, result.batches[0].sequence], [max - 1n, max, max]);
  for (const n of [-1n, max + 1n]) {
    await writeFile(input, inputAt(n));
    await assert.rejects(preview(), TypeError);
  }
});
