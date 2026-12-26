import { lstat } from "node:fs/promises";
import { resolve } from "node:path";
import { Wire, PavoError, parameters, parseFrame, type Params, type Result } from "./wire.ts";

export interface DiskOptions {
  cli: string;
  path: string;
  write?: boolean;
  maxGraphBytes?: number;
  timeoutMs?: number;
}
export interface ReadOptions {
  pageSize?: number;
  pinned?: boolean;
  explain?: boolean;
  steps?: number;
  bytes?: number;
}
type Done = { type: "done"; revision: number } & Params;
type Batch = { type: "batch" } & Result;
function decode(bytes: Buffer, op: string): Done | Batch {
  const data = parseFrame(bytes);
  const storageWrite = op === "set" && data?.type === "error" && data.code === "storage";
  if (data?.commitUnknown !== undefined && (!storageWrite || typeof data.commitUnknown !== "boolean")) {
    throw new Error("invalid disk commit status");
  }
  if (data?.type === "error" && typeof data.code === "string" && typeof data.message === "string") {
    // Old disk peers did not distinguish a rejected write from a failed refresh.
    const unknown = storageWrite && data.commitUnknown !== false;
    const hint = unknown ? " Commit outcome unknown. Reopen and check before retrying." : "";
    throw new PavoError(data.code, data.message + hint, unknown);
  }
  if (data?.type === "done" && Number.isSafeInteger(data.revision) && data.revision >= 0) {
    if (op === "set" && (!Number.isSafeInteger(data.changed) || data.changed < 0 || data.changed > 4096 ||
        !Number.isSafeInteger(data.encodedBytes) || data.encodedBytes < 0 ||
        (data.changed === 0) !== (data.encodedBytes === 0))) throw new Error("invalid disk write receipt");
    return data;
  }
  if (op === "set" || data?.type !== "batch" || !Array.isArray(data.columns) ||
      !data.columns.every((c: unknown) => typeof c === "string") ||
      !Array.isArray(data.rows) || !data.rows.every((row: unknown) =>
        Array.isArray(row) && row.length === data.columns.length)) throw new Error("invalid disk response");
  return data;
}

/** A single audited, local, indexed v2 database. No implicit write access. */
export class DiskSession {
  #wire: Wire;
  #busy = false;

  private constructor(wire: Wire) { this.#wire = wire; }

  static async open(options: DiskOptions): Promise<DiskSession> {
    const file = resolve(options.path);
    const timeout = options.timeoutMs ?? 120000;
    if (!(await lstat(file)).isFile() || !Number.isInteger(timeout) ||
        timeout <= 0 || timeout > 2147483647) throw new RangeError("invalid file or timeout");
    const args = ["--disk-session", file];
    if (options.write === true) args.push("--write");
    if (options.maxGraphBytes !== undefined) {
      const limit = options.maxGraphBytes;
      if (!Number.isInteger(limit) || limit < 1 || limit > 2 ** 32) throw new RangeError("invalid capacity");
      args.push("--max-graph-bytes", String(limit));
    }
    const session = new DiskSession(new Wire(resolve(options.cli), timeout, args));
    try {
      await session.info();
      return session;
    } catch (e) {
      await session.close();
      throw e;
    }
  }

  async close() {
    if (this.#busy) return this.#wire.abort();
    return this.#wire.close(true);
  }

  #send(op: string, fields: Params = {}) {
    const line = JSON.stringify(parameters({ ...fields, op })) + "\n";
    if (Buffer.byteLength(line) > 1024 * 1024) throw new RangeError("request exceeds 1 MiB");
    return this.#wire.exchange(op, line, bytes => decode(bytes, op));
  }

  async #done(op: string, fields: Params = {}): Promise<Done> {
    if (this.#busy) throw new PavoError("transaction", "session in use");
    this.#busy = true;
    try {
      const frame = await this.#send(op, fields);
      if (frame.type !== "done") {
        await this.#wire.abort();
        throw new PavoError("transport", "expected completion");
      }
      return frame;
    } catch (error) {
      if (error instanceof PavoError && error.commitUnknown) await this.#wire.close(true);
      throw error;
    } finally { this.#busy = false; }
  }

  info() { return this.#done("info"); }
  pin() { return this.#done("pin"); }
  unpin() { return this.#done("unpin"); }
  set(label: string, field: string, updates: { key: number | bigint | string; value: number | bigint }[]) {
    return this.#done("set", { label, field, updates });
  }

  async *pages(query: string, params: Params = {}, options: ReadOptions = {}): AsyncGenerator<Result> {
    if (this.#busy) throw new PavoError("transaction", "session in use");
    const fields: Params = { query, params, batchRows: options.pageSize ?? 256, pinned: options.pinned ?? false };
    if (options.bytes !== undefined) fields.bytes = options.bytes;
    if (options.steps !== undefined) fields.steps = options.steps;
    this.#busy = true;
    let pending = false;
    try {
      let frame = await this.#send(options.explain ? "explain" : "query", fields);
      while (frame.type === "batch") {
        pending = true;
        yield { columns: frame.columns, rows: frame.rows };
        pending = false;
        frame = await this.#send("next");
      }
    } finally {
      try {
        if (pending && !this.#wire.closed) {
          try {
            await this.#send("cancel");
            await this.#wire.abort();
            throw new PavoError("transport", "missing cancellation");
          } catch (e) {
            if (!(e instanceof PavoError && e.stage === "cancelled")) throw e;
          }
        }
      } finally { this.#busy = false; }
    }
  }

  async query(query: string, params: Params = {}, options: ReadOptions = {}): Promise<Result> {
    const result: Result = { columns: [], rows: [] };
    for await (const page of this.pages(query, params, options)) {
      result.columns = page.columns;
      result.rows.push(...page.rows);
    }
    return result;
  }
}
