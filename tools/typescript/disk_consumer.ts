/** Machine-readable half of tools/python/check_disk_clients.py. */
import { DiskSession, PavoError } from "./pavodb.ts";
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

const read = await DiskSession.open({ cli, path });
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
  await read.close();
  const writer = await DiskSession.open({ cli, path, write: true });
  try {
    await writer.pin();
    const {revision, changed} = await writer.set("V", "score", updates);
    const before = await writer.query(point, {id: 1}, {pinned: true});
    const now = await writer.query(point, {id: 1});
    await writer.unpin();
    const {audits} = await writer.info();
    console.log(JSON.stringify({scan, denied, missing, pages, first, after, budget,
      recovered, plan, revision, changed, before, now, audits},
      (_, v) => typeof v === "bigint" ? {i64: String(v)} : v));
  } finally { await writer.close(); }
} finally { await read.close(); }
