import { lstat } from "node:fs/promises";
import { resolve } from "node:path";
import { Wire, PavoError, parameters, parseFrame, type Params, type Result } from "./wire.ts";

export interface DiskOptions {
  cli: string;
  path: string;
  write?: boolean;
  profileOpen?: boolean;
  /** Retain bounded, unbound syntax including query literals in this child. */
  statementCache?: boolean;
  maxGraphBytes?: number;
  /** Per request and separately for idle shutdown after EOF. Defaults to 120 seconds. */
  timeoutMs?: number;
}
export interface ReadOptions {
  pageSize?: number;
  pinned?: boolean;
  explain?: boolean;
  steps?: number;
  bytes?: number;
  timing?: boolean;
  /** Opt in to one terminal report. Errors and cancellations have no revision. */
  onProfile?: (report: DiskProfile, revision: number | null) => void;
}
// Disk limits count only the UTF-8 JSON payload. Wire buffers also include LF.
const requestLine = 1024 * 1024 + 1;
const responseLine = 16 * 1024 * 1024 + 1;
type Count = number | bigint;
type Operator = {
  operator: string; detail: string; estimatedReads: Count | null;
  calls: Count | null; actualReads: Count | null; nodeRecords: Count | null; edgeRecords: Count | null;
};
export type DiskProfile = {
  complete: boolean; operators: Operator[]; steps: Count; bytes: Count;
  matchedRows: Count; rows: Count; batches: Count;
  timing: null | { firstRowNs: Count | null; lastRowNs: Count | null; consumerNs: Count; elapsedNs: Count };
};
export type ProfiledResult = Result & { revision: number; profile: DiskProfile };
export type StatementCacheStats = {
  entries: number; bytes: number; maxEntries: number; maxBytes: number;
  hits: number; misses: number; evictions: number; skipped: number;
};
export type OpenAudit = {
  nodes: Count; edges: Count; primaryKeys: Count; propertyKeys: Count; outgoingKeys: Count; incomingKeys: Count;
  endpointChecks: Count; endpointHits: Count;
  denseEdges: Count; packedEdges: Count; wideEdges: Count; directEdges: Count;
  nodePassNs: Count; edgePassNs: Count; finishNs: Count; auditNs: Count; openNs: Count;
};
export class ProfileError extends PavoError {
  readonly profile: DiskProfile;
  constructor(code: string, message: string, profile: DiskProfile) {
    super(code, message);
    this.profile = profile;
  }
}

type Done = { type: "done"; revision: number } & Params;
type Batch = { type: "batch" } & Result;
type Trace = {
  timing: boolean; pageSize: number; rows: number; batches: number;
  steps?: number; bytes?: number;
  report?: DiskProfile; revision?: number;
};

function count(n: unknown): n is Count {
  return typeof n === "bigint" ? n >= 0n && n < 2n ** 64n :
    typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
}

function checkAudit(info: Params, opening: Partial<OpenAudit>) {
  const a = info.openAudit as OpenAudit;
  const indexes = info.propertyIndexes as { nonNull: Count }[];
  const paths = ["denseEdges", "packedEdges", "wideEdges", "directEdges"] as const;
  const times = ["nodePassNs", "edgePassNs", "finishNs"] as const;
  const fields = ["nodes", "edges", "primaryKeys", "propertyKeys", "outgoingKeys", "incomingKeys",
    "endpointChecks", "endpointHits", "auditNs", "openNs", ...paths, ...times] as const;
  if (!a || !fields.every(k => count(a[k])) || !count(info.nodes) || !count(info.edges) ||
      info.audits !== 1 || !Array.isArray(indexes) || !indexes.every(i => count(i?.nonNull)) ||
      info.nodes !== a.nodes || a.nodes !== a.primaryKeys ||
      info.edges !== a.edges || a.edges !== a.outgoingKeys || a.edges !== a.incomingKeys ||
      paths.reduce((n, k) => n + BigInt(a[k]), 0n) !== BigInt(a.edges) ||
      indexes.reduce((n, i) => n + BigInt(i.nonNull), 0n) !== BigInt(a.propertyKeys) ||
      a.endpointChecks < a.edges || BigInt(a.endpointChecks) > 2n * BigInt(a.edges) ||
      a.endpointHits > a.endpointChecks ||
      times.reduce((n, k) => n + BigInt(a[k]), 0n) > a.auditNs || a.auditNs > a.openNs) {
    throw new Error("inconsistent disk audit");
  }
  // Keep an independent copy of the opening counters. A write may advance
  // the revision, but it never repeats the initial audit.
  if (opening.nodes === undefined) {
    for (const key of fields) opening[key] = a[key];
  } else if (fields.some(key => opening[key] !== a[key])) {
    throw new Error("disk opening audit changed");
  }
}

function checkStatementCache(info: Params, previous: Partial<StatementCacheStats>) {
  const stats = info.statementCache as StatementCacheStats;
  const limits = ["maxEntries", "maxBytes"] as const;
  const totals = ["hits", "misses", "evictions", "skipped"] as const;
  const fields = ["entries", "bytes", ...limits, ...totals] as const;
  if (!stats || !fields.every(k => Number.isSafeInteger(stats[k]) && stats[k] >= 0) ||
      !stats.maxEntries || !stats.maxBytes ||
      stats.entries > stats.maxEntries || stats.bytes > stats.maxBytes ||
      Boolean(stats.entries) !== Boolean(stats.bytes) ||
      stats.entries + stats.evictions + stats.skipped > stats.misses) {
    throw new Error("inconsistent statement cache");
  }
  // A fresh child receives info before its first read. Keep our own copy.
  if (previous.maxEntries === undefined) {
    if (totals.some(k => stats[k])) throw new Error("statement cache was not empty at open");
  } else if (limits.some(k => stats[k] !== previous[k]) || totals.some(k => stats[k] < previous[k]!)) {
    throw new Error("statement cache limits changed or counters decreased");
  }
  for (const key of [...limits, ...totals]) previous[key] = stats[key];
}

const access = new Set(["Empty", "NodeScan", "PrimaryKeySeek", "PrimaryKeyScan", "PropertySeek",
  "AdjacencySeek", "EdgeScan"]);
function validOperator(step: Operator, index: number) {
  if (typeof step?.operator !== "string" || !step.operator || typeof step.detail !== "string" ||
      (step.estimatedReads !== null && !count(step.estimatedReads))) return false;
  const reads = [step.calls, step.actualReads, step.nodeRecords, step.edgeRecords];
  return access.has(step.operator) ? reads.every(count) : index !== 0 && reads.every(v => v === null);
}

function finish(frame: Params, trace: Trace) {
  const p = frame.profile as DiskProfile;
  const done = frame.type === "done";
  if (!p || p.complete !== done || ![p.steps, p.bytes, p.matchedRows, p.rows, p.batches].every(count) ||
      !Array.isArray(p.operators) || (p.batches && !p.operators.length) || !p.operators.every(validOperator) ||
      (count(trace.steps) && p.steps > trace.steps) || (count(trace.bytes) && p.bytes > trace.bytes)) {
    throw new Error("invalid disk profile");
  }
  // A frame exceeding the output cap was offered to the callback but not sent.
  const rejected = !done && frame.code === "budget" && p.batches === trace.batches + 1 &&
    p.rows >= trace.rows && p.rows <= trace.rows + trace.pageSize;
  if (!rejected && (p.rows !== trace.rows || p.batches !== trace.batches)) {
    throw new Error("profile disagrees with received batches");
  }
  const t = p.timing;
  if (trace.timing) {
    if (!t || !count(t.consumerNs) || !count(t.elapsedNs) || t.consumerNs > t.elapsedNs) {
      throw new Error("invalid disk timing");
    }
    const { firstRowNs: first, lastRowNs: last } = t;
    // A failed read can have produced rows before the first batch was sent.
    if (first === null && last === null) {
      if (p.rows) throw new Error("missing row timing");
    } else if (!count(first) || !count(last) || first > last || last > t.elapsedNs || (done && !p.rows)) {
      throw new Error("inconsistent row timing");
    }
  } else if (t !== null) throw new Error("unexpected disk timing");
  trace.report = p;
  if (done) trace.revision = frame.revision as number;
  return p;
}

function decode(bytes: Buffer, op: string, revision: number | null, updates: number, pinned: number | null,
                trace?: Trace, opening?: Partial<OpenAudit>, cache?: Partial<StatementCacheStats>): Done | Batch {
  if (bytes.length > responseLine) throw new Error("disk response exceeds 16 MiB");
  const data = parseFrame(bytes);
  // A mixed response cannot confirm a write or deliver a profile callback.
  // Only the standalone CLI uses a top-level complete flag.
  if (data?.complete !== undefined || data?.error !== undefined ||
      (data?.type !== "error" && (data?.code !== undefined || data?.message !== undefined)) ||
      (data?.type !== "batch" && (data?.columns !== undefined || data?.rows !== undefined)) ||
      (data?.type !== "done" && data?.revision !== undefined) ||
      ((data?.type !== "done" || op !== "set") && (data?.changed !== undefined || data?.encodedBytes !== undefined))) {
    throw new Error("conflicting disk response fields");
  }
  if (data?.profile !== undefined && (!trace || data.type === "batch")) throw new Error("unexpected profile");
  if (data?.openAudit !== undefined && (!opening || data.type !== "done")) throw new Error("unexpected audit");
  if (data?.statementCache !== undefined && (!cache || data.type !== "done")) {
    throw new Error("unexpected statement cache");
  }
  if (op === "cancel" && (data?.type !== "error" || data.code !== "cancelled")) {
    throw new Error("invalid cancellation reply");
  }
  const storageWrite = op === "set" && data?.type === "error" && data.code === "storage";
  if (data?.commitUnknown !== undefined && (!storageWrite || typeof data.commitUnknown !== "boolean")) {
    throw new Error("invalid disk commit status");
  }
  if (data?.type === "error" && typeof data.code === "string" && typeof data.message === "string") {
    // Unsupported or malformed requests can fail before profile dispatch.
    if (trace && (data.profile !== undefined || trace.batches || data.code !== "protocol")) {
      throw new ProfileError(data.code, data.message, finish(data, trace));
    }
    // Old disk peers did not distinguish a rejected write from a failed refresh.
    const unknown = storageWrite && data.commitUnknown !== false;
    const hint = unknown ? " Commit outcome unknown. Reopen and check before retrying." : "";
    throw new PavoError(data.code, data.message + hint, unknown);
  }
  if (data?.type === "done" && Number.isSafeInteger(data.revision) && data.revision >= 0) {
    if (op === "set") {
      if (revision === null || updates < 1 || updates > 4096 ||
          !Number.isSafeInteger(data.changed) || data.changed < 0 || data.changed > updates ||
          !Number.isSafeInteger(data.encodedBytes) || data.encodedBytes < 0 ||
          (data.changed === 0) !== (data.encodedBytes === 0)) throw new Error("invalid disk write receipt");
      if (data.changed !== 0) revision++;
    }
    // Even an empty read must deliver its column names before completion.
    if (op === "query" || op === "explain" || op === "profile" || data.revision !== revision) {
      throw new Error("unexpected disk completion");
    }
    if (op === "info" && data.pinnedRevision !== undefined && data.pinnedRevision !== pinned) {
      throw new Error("unexpected pinned revision");
    }
    if (trace) finish(data, trace);
    if (opening) checkAudit(data, opening);
    if (cache) checkStatementCache(data, cache);
    return data;
  }
  if (!["query", "explain", "profile", "next"].includes(op) || data?.type !== "batch" ||
      !Array.isArray(data.columns) || data.columns.length === 0 ||
      !data.columns.every((c: unknown) => typeof c === "string") ||
      !Array.isArray(data.rows) || (op === "next" && data.rows.length === 0) ||
      !data.rows.every((row: unknown) => Array.isArray(row) && row.length === data.columns.length)) {
    throw new Error("invalid disk response");
  }
  if (trace) {
    trace.rows += data.rows.length;
    trace.batches++;
  }
  return data;
}

/** A single audited, local, indexed v2 database. No implicit write access. */
export class DiskSession {
  #wire: Wire;
  #opening?: Partial<OpenAudit>;
  #cache?: Partial<StatementCacheStats>;
  #busy = false;
  #closing?: Promise<void>;
  #revision = 0;
  #pinnedRevision: number | null = null;
  #scoped = false;

  private constructor(wire: Wire) { this.#wire = wire; }

  static async open(options: DiskOptions): Promise<DiskSession> {
    const file = resolve(options.path);
    const timeout = options.timeoutMs ?? 120000;
    if (!(await lstat(file)).isFile() || !Number.isInteger(timeout) ||
        timeout <= 0 || timeout > 2147483647) throw new RangeError("invalid file or timeout");
    const args = ["--disk-session", file];
    if (options.write === true) args.push("--write");
    const profileOpen = options.profileOpen;
    if (profileOpen !== undefined && typeof profileOpen !== "boolean") throw new TypeError("invalid profileOpen");
    if (profileOpen) args.push("--profile-open");
    const cache = options.statementCache;
    if (cache !== undefined && typeof cache !== "boolean") throw new TypeError("invalid statementCache");
    if (cache) args.push("--statement-cache");
    if (options.maxGraphBytes !== undefined) {
      const limit = options.maxGraphBytes;
      if (!Number.isInteger(limit) || limit < 1 || limit > 2 ** 32) throw new RangeError("invalid capacity");
      args.push("--max-graph-bytes", String(limit));
    }
    const session = new DiskSession(new Wire(resolve(options.cli), timeout, args));
    if (profileOpen) session.#opening = {};
    if (cache) session.#cache = {};
    try {
      await session.info();
      return session;
    } catch (e) {
      await session.#stop("cleanup").catch(() => {});
      throw e;
    }
  }

  close(): Promise<void> {
    return this.#stop(this.#busy ? "abort" : "eof");
  }

  #stop(mode: "abort" | "eof" | "cleanup"): Promise<void> {
    if (this.#closing) return this.#closing;
    const stopped = mode === "abort" ? this.#wire.abort() : this.#wire.close(mode);
    // Concurrent callers share the outcome. Later cleanup is a no-op, even
    // when a previous close already reported a timeout or abnormal exit.
    return this.#closing = stopped.finally(() => { this.#closing = Promise.resolve(); });
  }

  #checkIdle() {
    if (this.#closing || this.#wire.closed) throw new PavoError("transport", "session closed");
    if (this.#busy) throw new PavoError("transaction", "session in use");
  }

  #send(op: string, fields: Params = {}, snapshot = false, trace?: Trace) {
    const line = JSON.stringify(parameters({ ...fields, op })) + "\n";
    if (Buffer.byteLength(line) > requestLine) throw new RangeError("request exceeds 1 MiB");
    const revision = snapshot ? this.#pinnedRevision : this.#revision;
    const count = Array.isArray(fields.updates) ? fields.updates.length : 0;
    const opening = op === "info" ? this.#opening : undefined;
    const cache = op === "info" ? this.#cache : undefined;
    return this.#wire.exchange(op, line, bytes =>
      decode(bytes, op, revision, count, this.#pinnedRevision, trace, opening, cache));
  }

  async #done(op: string, fields: Params = {}): Promise<Done> {
    this.#checkIdle();
    this.#busy = true;
    try {
      const frame = await this.#send(op, fields);
      if (frame.type !== "done") {
        await this.#wire.abort();
        throw new PavoError("transport", "expected completion");
      }
      this.#revision = frame.revision;
      if (op === "pin") this.#pinnedRevision = frame.revision;
      if (op === "unpin") this.#pinnedRevision = null;
      return frame;
    } catch (error) {
      if (error instanceof PavoError && error.commitUnknown) await this.#stop("cleanup").catch(() => {});
      throw error;
    } finally { this.#busy = false; }
  }

  info(): Promise<Done & {
    pinnedRevision?: number | null; openAudit?: OpenAudit; statementCache?: StatementCacheStats;
  }> {
    return this.#done("info");
  }

  async #manualPin(op: "pin" | "unpin") {
    if (this.#scoped) throw new PavoError("transaction", "snapshot managed by withPinned");
    return this.#done(op);
  }
  pin() { return this.#manualPin("pin"); }
  unpin() { return this.#manualPin("unpin"); }

  async #releasePin() {
    if (this.#closing || this.#wire.closed) throw new PavoError("transport", "session closed");
    try {
      await this.#done("unpin");
    } catch (error) {
      // Failed release leaves the snapshot state uncertain. Do not reuse the session.
      await this.#stop(this.#busy ? "abort" : "cleanup").catch(() => {});
      throw error;
    }
  }

  /** Release the snapshot on scope exit. Read it explicitly with { pinned: true }. */
  async withPinned<T>(work: (revision: number) => T | Promise<T>): Promise<T> {
    if (typeof work !== "function") throw new TypeError("expected a snapshot callback");
    if (this.#closing || this.#wire.closed) throw new PavoError("transport", "session closed");
    if (this.#scoped || this.#pinnedRevision !== null) {
      throw new PavoError("transaction", "snapshot already pinned");
    }
    this.#scoped = true;
    try {
      const { revision } = await this.#done("pin");
      let result: T;
      try {
        result = await work(revision);
      } catch (error) {
        // Never replace a callback failure, especially an uncertain write, with a cleanup error.
        await this.#releasePin().catch(() => {});
        throw error;
      }
      await this.#releasePin();
      return result;
    } finally { this.#scoped = false; }
  }

  set(label: string, field: string, updates: { key: number | bigint | string; value: number | bigint }[]) {
    return this.#done("set", { label, field, updates });
  }

  async *pages(query: string, params: Params = {}, options: ReadOptions = {}): AsyncGenerator<Result> {
    this.#checkIdle();
    const pageSize = options.pageSize ?? 256;
    const pinned = options.pinned ?? false;
    const explain = options.explain ?? false;
    const { timing = false, onProfile } = options;
    if (typeof timing !== "boolean" || (timing && !onProfile)) {
      throw new TypeError("timing requires a profiled read");
    }
    if (onProfile !== undefined && (explain || typeof onProfile !== "function")) {
      throw new TypeError("expected a profile callback without explain");
    }
    const { bytes, steps } = options;
    const trace: Trace | undefined = onProfile && { timing, pageSize, bytes, steps, rows: 0, batches: 0 };
    const fields: Params = { query, params, batchRows: pageSize, pinned };
    if (trace) fields.timing = timing;
    if (bytes !== undefined) fields.bytes = bytes;
    if (steps !== undefined) fields.steps = steps;
    this.#busy = true;
    let pending = false;
    try {
      let frame = await this.#send(trace ? "profile" : explain ? "explain" : "query", fields, pinned, trace);
      // Do not let callers editing a yielded page change the expected schema.
      let schema: string[] | undefined;
      let last = false;
      while (frame.type === "batch") {
        const { columns, rows } = frame;
        schema ??= columns.slice();
        if (last || columns.length !== schema.length || schema.some((c, i) => c !== columns[i]) ||
            (!explain && rows.length > pageSize)) {
          await this.#wire.abort();
          throw new PavoError("transport", "inconsistent disk batches");
        }
        last = explain || rows.length === 0;
        pending = true;
        yield { columns, rows };
        pending = false;
        frame = await this.#send("next", {}, pinned, trace);
      }
    } finally {
      try {
        if (pending && !this.#closing) {
          try {
            await this.#send("cancel", {}, pinned, trace);
          } catch (e) {
            if (!(e instanceof PavoError && e.stage === "cancelled")) throw e;
          }
        }
      } finally {
        this.#busy = false;
        if (trace?.report) await onProfile?.(trace.report, trace.revision ?? null);
      }
    }
  }

  async query(query: string, params: Params = {}, options: ReadOptions = {}): Promise<Result> {
    const result: Result = { columns: [], rows: [] };
    for await (const page of this.pages(query, params, options)) {
      result.columns = page.columns;
      for (const row of page.rows) result.rows.push(row);
    }
    return result;
  }

  /** Collect rows and measurements from the same read. Row timing is opt-in. */
  async profile(query: string, params: Params = {},
                options: Omit<ReadOptions, "explain" | "onProfile"> = {}): Promise<ProfiledResult> {
    let measurement: { revision: number; profile: DiskProfile } | undefined;
    const result = await this.query(query, params, {
      ...options,
      onProfile(profile, revision) {
        if (revision !== null) measurement = { profile, revision };
      },
    });
    if (!measurement) {
      await this.#wire.abort();
      throw new PavoError("transport", "missing profile completion");
    }
    return { ...result, ...measurement };
  }
}
