import { lstat } from "node:fs/promises";
import { resolve } from "node:path";
import { Wire, PavoError, parameters, type Params, type Result } from "./wire.ts";

export { PavoError, type Params, type Result, type Value } from "./wire.ts";

export interface OpenOptions {
  runner?: string;
  path?: string;
  create?: boolean;
  readOnly?: boolean;
  timeoutMs?: number;
  /** V2 file record-value limit at open and commit. Omit for the runner default. */
  maxGraphBytes?: number;
}

declare const planBrand: unique symbol;
export type Prepared = { readonly [planBrand]: true };
export interface Transaction {
  query(statement: string | Prepared, params?: Params, pageSize?: number): Promise<Result>;
  call(name: string, options?: Params, pageSize?: number): Promise<Result>;
}
type Work<T> = (tx: Transaction) => T | Promise<T>;

const procedure = /^[A-Za-z_][A-Za-z_0-9]*\.[A-Za-z_][A-Za-z_0-9]*$/;

/** One process, one database, one active operation at a time. */
export class Session implements Transaction {
  #wire: Wire;
  #readOnly: boolean;
  #plans = new WeakMap<Prepared, number>();
  #busy = false;
  #closing?: Promise<void>;

  private constructor(wire: Wire, readOnly: boolean) {
    this.#wire = wire;
    this.#readOnly = readOnly;
  }

  static async open({
    runner = process.env.PAVO_RUNNER, path = ":memory:", create = false,
    readOnly = !create && path !== ":memory:", timeoutMs = 30_000, maxGraphBytes,
  }: OpenOptions = {}): Promise<Session> {
    if (!runner || typeof runner !== "string") throw new TypeError("supply a trusted runner path");
    if (!path || typeof path !== "string" || !path.isWellFormed()) throw new TypeError("invalid path");
    if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 0x7fffffff) {
      throw new RangeError("invalid timeoutMs");
    }
    if (typeof create !== "boolean" || typeof readOnly !== "boolean" ||
        (readOnly && create) || (path === ":memory:" && (create || readOnly))) {
      throw new TypeError("incompatible file options");
    }
    if (maxGraphBytes !== undefined) {
      if (typeof maxGraphBytes !== "number") throw new TypeError("maxGraphBytes must be a number");
      // The runner (which may differ in bitness) enforces its own lower ceiling.
      if (!Number.isInteger(maxGraphBytes) || maxGraphBytes < 1 || maxGraphBytes > 2 ** 32) {
        throw new RangeError("maxGraphBytes must be an integer between 1 and 4294967296");
      }
      if (path === ":memory:") throw new TypeError("maxGraphBytes requires a database file");
    }
    const existing = !create && path !== ":memory:";
    if (path !== ":memory:") {
      path = resolve(path);
      const info = await lstat(path).catch((error: NodeJS.ErrnoException) => {
        if (!create || error.code !== "ENOENT") throw error;
      });
      if (info && (create || !info.isFile())) throw new Error("expected a new path or an existing regular file");
    }
    const wire = new Wire(resolve(runner), timeoutMs);
    try {
      await wire.rpc("open", { path, existing, readOnly, maxGraphBytes });
      return new Session(wire, readOnly);
    } catch (error) {
      await wire.abort();
      throw error;
    }
  }

  async #serial<T>(work: () => Promise<T>): Promise<T> {
    if (this.#busy) throw new PavoError("transaction", "session busy; use tx serially");
    if (this.#closing || this.#wire.closed) throw new PavoError("transport", "session closed");
    this.#busy = true;
    try { return await work(); } finally { this.#busy = false; }
  }

  prepare(query: string): Promise<Prepared> {
    return this.#serial(async () => {
      if (typeof query !== "string" || !query.isWellFormed()) throw new TypeError("invalid Cypher text");
      const { handle } = await this.#wire.rpc("prepare", { query });
      if (typeof handle !== "number" || !Number.isSafeInteger(handle) || handle <= 0) {
        await this.#wire.abort();
        throw new PavoError("transport", "invalid prepared handle");
      }
      const plan = Object.freeze({}) as Prepared;
      this.#plans.set(plan, handle);
      return plan;
    });
  }

  query(statement: string | Prepared, params?: Params, pageSize?: number): Promise<Result> {
    return this.read(tx => tx.query(statement, params, pageSize));
  }

  call(name: string, options?: Params, pageSize?: number): Promise<Result> {
    return this.read(tx => tx.call(name, options, pageSize));
  }

  read<T>(work: Work<T>): Promise<T> { return this.#transaction(true, work); }
  write<T>(work: Work<T>): Promise<T> { return this.#transaction(false, work); }

  async #execute(statement: string | Prepared, params: unknown, pageSize = 256): Promise<Result> {
    if (!Number.isInteger(pageSize) || pageSize < 1 || pageSize > 0x7fffffff) {
      throw new RangeError("invalid pageSize");
    }
    const handle = typeof statement === "string" ? undefined : this.#plans.get(statement);
    const query = typeof statement === "string" ? statement : undefined;
    if (!handle && !query?.isWellFormed()) throw new TypeError("expected Cypher or a plan from this session");
    let page = await this.#wire.rpc("execute", { query, handle, params, pageSize }, true);
    const { columns, rows } = page;
    while (page.more) {
      page = await this.#wire.rpc("fetch", {}, true);
      if (page.columns.length !== columns.length || page.columns.some((v, i) => v !== columns[i])) {
        await this.#wire.abort();
        throw new PavoError("transport", "schema changed during fetch");
      }
      for (const row of page.rows) rows.push(row);
    }
    return { columns, rows };
  }

  #transaction<T>(readOnly: boolean, work: Work<T>): Promise<T> {
    return this.#serial(async () => {
      if (!readOnly && this.#readOnly) throw new PavoError("transaction", "read-only database file");
      let active = true;
      let failed = false;
      let pending: Promise<void> | undefined;
      // Observe even a rejected query caught by the callback. Never commit a partial batch.
      const run = (request: () => Promise<Result>): Promise<Result> => {
        if (!active || pending || failed) {
          failed = true;
          return Promise.reject(new PavoError("transaction", "inactive, busy or failed transaction"));
        }
        const result = Promise.resolve().then(request);
        pending = result.then(
          () => { pending = undefined; },
          () => { failed = true; pending = undefined; },
        );
        return result;
      };
      const tx: Transaction = {
        query: (text, params = {}, size) => run(() => this.#execute(text, parameters(params), size)),
        call: (name, options, size) => run(() => {
          if (typeof name !== "string" || !procedure.test(name)) throw new TypeError("invalid procedure name");
          const args = options === undefined ? "" : "$options";
          const params = options === undefined ? {} : { options: parameters(options) };
          return this.#execute(`CALL ${name}(${args}) RETURN *`, params, size);
        }),
      };

      await this.#wire.rpc("begin", { readOnly }, true);
      let value: T;
      try {
        value = await work(tx);
        active = false;
        if (pending || failed) throw new PavoError("transaction", "unfinished or failed query; rollback required");
      } catch (error) {
        active = false;
        await pending;
        if (!this.#wire.closed) {
          try { await this.#wire.rpc("rollback"); } catch { await this.#wire.abort(); }
        }
        throw error;
      }
      try {
        await this.#wire.rpc("commit");
      } catch (error) {
        // A rejected commit (e.g. exceeding maxGraphBytes) can still have a
        // healthy runner. Release its file cleanly so read-only reopen works.
        // A transport failure already retired the child inside rpc().
        await this.#wire.close().catch(() => this.#wire.abort());
        // An explicit guard rejection, e.g. a protected import receipt, happens
        // before storage commit. Only a write with no reliable outcome needs a check.
        if (error instanceof PavoError && !readOnly && !error.commitUnknown &&
            ["storage", "transport", "timeout"].includes(error.stage)) {
          throw new PavoError(error.stage, error.detail + " Check persisted data before retrying.", true);
        }
        throw error;
      }
      return value;
    });
  }

  close(): Promise<void> {
    if (this.#busy) return Promise.reject(new PavoError("transaction", "cannot close a busy session"));
    return this.#closing ??= this.#wire.close().catch(async error => {
      await this.#wire.abort();
      throw error;
    });
  }

  [Symbol.asyncDispose](): Promise<void> { return this.close(); }
}

export { DiskSession, type DiskOptions, type ReadOptions, type StatementCacheStats } from "./disk.ts";
