/** Machine-readable half of tools/python/check_disk_clients.py. */
import { DiskSession, PavoError } from "./pavodb.ts";
import { ProfileError } from "./disk.ts";
import { readFileSync } from "node:fs";
import { Wire } from "./wire.ts";

const [, , cli, path, receiptFile] = process.argv;
const { all, point, series: input } = JSON.parse(readFileSync(0, "utf8"));
async function rejected(task: Promise<unknown>) {
  try { await task; } catch (e) {
    if (e instanceof PavoError) return e.stage;
    throw e;
  }
  throw new Error("request unexpectedly succeeded");
}

async function profilesFor(db: DiskSession) {
  const { openAudit } = await db.info();
  if (!openAudit) throw new Error("missing audit");
  const audit = Object.fromEntries(Object.entries(openAudit).filter(([k]) => !k.endsWith("Ns")));
  const reports: unknown[] = [];
  const interrupted = [];
  for await (const page of db.pages(all, {}, { pageSize: 1, onProfile: (...pair) => reports.push(pair) })) {
    interrupted.push(page.rows);
    if (interrupted.length === 2) break;
  }
  const { profile, ...rows } = await db.profile(all, {}, { pageSize: 1, timing: true });
  const { timing, ...counts } = profile;
  if (!timing) throw new Error("missing row timing");
  const miss = await db.profile(point, {id: 99});
  const failures = [];
  for (const [query, options] of [[point, {}], [all, {steps: 1}]] as const) {
    try {
      await db.profile(query, {}, options);
      throw new Error("invalid profile succeeded");
    } catch (e) {
      if (!(e instanceof ProfileError)) throw e;
      failures.push([e.stage, e.profile]);
    }
  }
  return {audit, interrupted, reports, scan: {...rows, profile: counts}, miss, failures};
}

// This helper runs serially in its own Node process. Preserve the actual response
// for the harness but give the real client decoder an empty frame exactly once.
async function discardReceipt(file: string, target: number) {
  const db = await DiskSession.open({ cli, path: file, write: true });
  const replies: Buffer[] = [];
  const operations: string[] = [];
  let stage: string, unknown: boolean;
  const send = Wire.prototype.exchange;
  try {
    Wire.prototype.exchange = function<T>(this: Wire, op: string, line: string,
        decode: (bytes: Buffer) => T): Promise<T> {
      operations.push(op);
      if (op === "pin") return send.call(this, op, line, decode) as Promise<T>;
      if (op !== "set") throw new Error("unexpected request while discarding set reply");
      return send.call(this, op, line, (frame: Buffer) => {
        replies.push(frame);
        return decode(Buffer.alloc(0));
      }) as Promise<T>;
    };
    try {
      await db.withPinned(() =>
        db.set("V", "score", [{key: 2, value: 41}, {key: target, value: 31}]));
      throw new Error("missing receipt treated as success");
    } catch (error) {
      if (!(error instanceof PavoError)) throw error;
      stage = error.stage;
      unknown = error.commitUnknown;
    } finally {
      Wire.prototype.exchange = send;
    }
    if (replies.length !== 1 || operations.join(",") !== "pin,set" ||
        await rejected(db.info()) !== "transport") {
      throw new Error("request repeated or connection not retired");
    }
  } finally { await db.close(); }
  const reply = JSON.parse(replies[0].toString("utf8"));
  const recovered = await DiskSession.open({ cli, path: file, write: true });
  try {
    const {rows} = await recovered.query(all);
    return {stage, unknown, actual: reply.type, code: reply.code ?? null,
      changed: reply.changed ?? null, rows};
  } finally { await recovered.close(); }
}

let series;
if (input) {
  const { previewImportSeries } = await import("./pavodb.ts");
  series = await previewImportSeries(input.database, "crm", input.file, {cli});
}
const lost = receiptFile
  ? [await discardReceipt(receiptFile, 999), await discardReceipt(receiptFile, 3)] : undefined;

const read = await DiskSession.open({ cli, path, profileOpen: true });
const updates = [{ key: 1, value: 9223372036854775806n }];
try {
  const scan = await read.query(all);
  const denied = await rejected(read.set("V", "score", updates));
  const missing = await rejected(read.query(point));
  const pages = [];
  for await (const page of read.pages(all, {}, {pageSize: 1})) pages.push(page.rows);
  let first;
  for await (const page of read.pages(all, {}, {pageSize: 1})) {
    first = page.rows;
    break;
  }
  const after = await read.query(point, {id: 1});
  const budget = await rejected(read.query(all, {}, {steps: 1}));
  const recovered = await read.query(point, {id: 2});
  const plan = await read.query(point, {id: 1}, {explain: true});
  const measured = await profilesFor(read);
  await read.close();
  const writer = await DiskSession.open({ cli, path, write: true, profileOpen: true, statementCache: true });
  try {
    const warm = await writer.query(point, {id: 2});
    const cachedPlan = await writer.query(point, {id: 1}, {explain: true});
    const {receipt, before, oldProfile} = await writer.withPinned(async pinned => {
      const receipt = await writer.set("V", "score", updates);
      if (pinned !== 0 || (await writer.info()).pinnedRevision !== pinned) {
        throw new Error("incorrect pinned revision after commit");
      }
      return {receipt, before: await writer.query(point, {id: 1}, {pinned: true}),
        oldProfile: await writer.profile(point, {id: 1}, {pinned: true})};
    });
    const {revision, changed} = receipt;
    const now = await writer.query(point, {id: 1});
    const profiles = {...measured, before: oldProfile, now: await writer.profile(point, {id: 1})};
    const {audits, pinnedRevision, statementCache: cache} = await writer.info();
    if (pinnedRevision !== null) throw new Error("snapshot still held");
    console.log(JSON.stringify({scan, denied, missing, pages, first, after, budget,
      recovered, plan, revision, changed, before, now, audits, profiles, warm, cachedPlan, cache, lost, series},
      (_, v) => typeof v === "bigint" ? {i64: String(v)} : v));
  } finally { await writer.close(); }
} finally { await read.close(); }
