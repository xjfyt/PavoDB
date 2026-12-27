import { spawn, type ChildProcessByStdio } from "node:child_process";
import type { Readable, Writable } from "node:stream";

export type Value = null | boolean | number | bigint | string | Value[] | Params;
export interface Params { [key: string]: Value }
export interface Result { columns: string[]; rows: Value[][] }
interface Page extends Result { more: boolean; handle?: number }

export class PavoError extends Error {
  readonly stage: string;
  readonly detail: string;
  readonly commitUnknown: boolean;

  constructor(stage: string, message: string, commitUnknown = false) {
    super(`${stage}: ${message}`);
    this.name = "PavoError";
    this.stage = stage;
    this.detail = message;
    this.commitUnknown = commitUnknown;
  }
}

// Node 24 can emit a JSON number without routing its digits through a double.
function encode(value: Value, depth = 0): unknown {
  if (depth > 64) throw new RangeError("parameter nesting exceeds 64");
  if (typeof value === "bigint") {
    if (BigInt.asIntN(64, value) !== value) throw new RangeError("integer outside INT64");
    return (JSON as JSON & { rawJSON(text: string): unknown }).rawJSON(String(value));
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) throw new RangeError("expected a finite number");
    if (Number.isInteger(value) && !Number.isSafeInteger(value)) {
      throw new RangeError("pass large integers as bigint");
    }
    return value;
  }
  if (typeof value === "string") {
    if (!value.isWellFormed()) throw new TypeError("unpaired surrogate in string");
    return value;
  }
  if (value === null || typeof value === "boolean") return value;
  if (Array.isArray(value)) return Array.from(value, v => encode(v, depth + 1));
  if (typeof value !== "object" || ![null, Object.prototype].includes(Object.getPrototypeOf(value))) {
    throw new TypeError("expected plain JSON values or bigint");
  }
  const out = Object.create(null);
  for (const [key, item] of Object.entries(value)) {
    if (!key.isWellFormed()) throw new TypeError("unpaired surrogate in key");
    out[key] = encode(item, depth + 1);
  }
  return out;
}

export function parameters(value: Params): unknown {
  if (!value || Array.isArray(value) || typeof value !== "object") {
    throw new TypeError("expected a parameter object");
  }
  return encode(value);
}

export function parseFrame(bytes: Buffer, numbers: "values" | "counts" = "values") {
  // JSON.parse calls the reviver for each surviving member, each array
  // element and once with a synthetic holder for the root (even for key "").
  let members = -1;
  // Preserve a leading BOM so the JSON parser rejects it, as the Python SDK does.
  const frame = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes),
    function (this: unknown, _: string, value: unknown, context?: { source?: string }) {
      if (!Array.isArray(this)) members++;
      // A fraction can round to an integer or underflow to zero in JSON.parse.
      // Only import reports consist entirely of unsigned integer fields.
      if (numbers === "counts" && typeof value === "number") {
        const token = context?.source;
        if (token === "-0") return 0; // Python decodes this integer as zero.
        if (!token || !/^\d+$/.test(token)) throw new Error("expected an unsigned integer");
      }
      if (typeof value === "number" && !Number.isFinite(value)) {
        throw new Error("non-finite number in response");
      }
      if (typeof value === "number" && Number.isInteger(value) && !Number.isSafeInteger(value)) {
        const token = context?.source;
        if (!token) throw new Error("missing JSON source");
        if (/^-?\d+$/.test(token)) return BigInt(token);
      }
      return value;
    });
  // Syntax and UTF-8 are already valid. Each colon outside strings denotes
  // one original member. Any difference means a repeated name was overwritten.
  let quoted = false;
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if (b === 0x22) quoted = !quoted;
    else if (quoted && b === 0x5c) i++;
    else if (!quoted && b === 0x3a) members--;
  }
  if (members !== 0) throw new Error("duplicate JSON field in response");
  return frame;
}

function decode(bytes: Buffer, id: number, inTransaction: boolean): Page {
  const data = parseFrame(bytes);
  if (data?.id !== id || typeof data.ok !== "boolean") throw new Error("invalid response");
  if (!data.ok) {
    if (typeof data.stage !== "string" || typeof data.error !== "string") throw new Error("invalid error");
    throw new PavoError(data.stage, data.error);
  }
  const { columns, rows, more } = data;
  if (data.inTransaction !== inTransaction ||
      !Array.isArray(columns) || columns.some(c => typeof c !== "string") ||
      !Array.isArray(rows) || rows.some(r => !Array.isArray(r) || r.length !== columns.length) ||
      typeof more !== "boolean" || (more && rows.length === 0)) throw new Error("inconsistent response");
  return data;
}

const MiB = 1024 * 1024;

/** One trusted, serial JSONL endpoint. A lost reply permanently retires this child. */
export class Wire {
  #proc: ChildProcessByStdio<Writable, Readable, null>;
  #timeout: number;
  #id = 0;
  #reject?: (error: Error) => void;
  #receive?: (chunk: Buffer) => void;
  #exited: Promise<void>;
  #closed = false;
  #aborted = false;

  constructor(runner: string, timeout: number, args: string[] = []) {
    this.#timeout = timeout;
    const proc = this.#proc = spawn(runner, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
    this.#exited = new Promise(resolve => proc.once("close", () => {
      this.#closed = true;
      this.#reject?.(new Error("runner exited"));
      resolve();
    }));
    const broken = (error: Error) => {
      this.#reject?.(error);
      this.#terminate();
    };
    proc.on("error", broken);
    proc.stdin.on("error", broken);
    proc.stdout.on("error", broken);
    proc.stdout.on("data", (chunk: Buffer) => {
      if (this.#receive) this.#receive(chunk);
      else this.#terminate();
    });
  }

  get closed(): boolean { return this.#closed; }

  #terminate() {
    if (this.#closed) return;
    this.#closed = true;
    this.#proc.kill("SIGKILL");
  }

  abort(): Promise<void> {
    // A failed exchange already reports the error, even if the child exited first.
    this.#aborted = true;
    this.#terminate();
    return this.#exited;
  }

  async close(mode: "rpc" | "eof" | "cleanup" = "rpc"): Promise<void> {
    if (this.#aborted) return this.#exited;
    // Disk sessions acknowledge shutdown only by exiting after EOF. The ordinary
    // runner acknowledges its close RPC first. Fault cleanup stays bounded too.
    const graceful = mode === "eof";
    if (this.closed) {
      await this.#exited;
    } else {
      if (mode === "rpc") await this.rpc("close");
      this.#proc.stdin.end();
      let expired = false;
      const timer = setTimeout(() => {
        expired = true;
        this.abort();
      }, graceful ? this.#timeout : 2000);
      try { await this.#exited; } finally { clearTimeout(timer); }
      if (graceful && expired) throw new PavoError("timeout", "disk session close timed out");
    }
    if (graceful && this.#proc.exitCode !== 0) {
      throw new PavoError("transport", "disk session exited abnormally during close");
    }
  }

  async rpc(op: string, fields: Record<string, unknown> = {}, inTransaction = false): Promise<Page> {
    if (this.closed) throw new PavoError("transport", "session closed");
    if (this.#receive) throw new PavoError("transaction", "request in progress");
    const id = ++this.#id;
    const line = JSON.stringify({ ...fields, id, op }) + "\n";
    if (Buffer.byteLength(line) > 4 * MiB) throw new RangeError("request exceeds 4 MiB");

    return this.exchange(op, line, bytes => decode(bytes, id, inTransaction));
  }

  async exchange<T>(op: string, line: string, read: (bytes: Buffer) => T): Promise<T> {
    if (this.closed) throw new PavoError("transport", "session closed");
    if (this.#receive) throw new PavoError("transaction", "request in progress");
    let expired = false;
    const timer = setTimeout(() => {
      expired = true;
      this.#reject?.(new Error("request timed out"));
    }, this.#timeout);
    try {
      const bytes = await new Promise<Buffer>((accept, reject) => {
        const chunks: Buffer[] = [];
        let total = 0;
        this.#reject = reject;
        this.#receive = chunk => {
          total += chunk.length;
          const lf = chunk.indexOf(10);
          if (total > 16 * MiB + 1024 || (lf >= 0 && lf !== chunk.length - 1)) {
            reject(new Error("invalid JSONL frame"));
            return;
          }
          chunks.push(chunk);
          if (lf !== -1) {
            this.#receive = undefined;
            accept(Buffer.concat(chunks, total));
          }
        };
        this.#proc.stdin.write(line);
      });
      return read(bytes);
    } catch (error) {
      if (error instanceof PavoError) throw error;
      await this.abort();
      // Session owns the read/write mode of an ordinary commit.
      const uncertain = op === "set";
      const hint = uncertain ? " Check persisted data before retrying." : "";
      throw new PavoError(expired ? "timeout" : "transport", op + " failed." + hint, uncertain);
    } finally {
      clearTimeout(timer);
      this.#reject = this.#receive = undefined;
    }
  }
}
