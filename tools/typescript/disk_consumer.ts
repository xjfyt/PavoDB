/** Machine-readable half of tools/python/check_disk_clients.py. */
import { DiskSession, PavoError } from "./pavodb.ts";
import { ProfileError } from "./disk.ts";
import { readFileSync } from "node:fs";

const [, , cli, path] = process.argv;
const { all, point } = JSON.parse(readFileSync(0, "utf8"));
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
  const writer = await DiskSession.open({ cli, path, write: true });
  try {
    await writer.pin();
    const {revision, changed} = await writer.set("V", "score", updates);
    const before = await writer.query(point, {id: 1}, {pinned: true});
    const now = await writer.query(point, {id: 1});
    const profiles = {...measured, before: await writer.profile(point, {id: 1}, {pinned: true}),
      now: await writer.profile(point, {id: 1})};
    await writer.unpin();
    const {audits} = await writer.info();
    console.log(JSON.stringify({scan, denied, missing, pages, first, after, budget,
      recovered, plan, revision, changed, before, now, audits, profiles},
      (_, v) => typeof v === "bigint" ? {i64: String(v)} : v));
  } finally { await writer.close(); }
} finally { await read.close(); }
