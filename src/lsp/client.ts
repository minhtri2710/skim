import type { Subprocess } from "bun";

/** A position in a text document: 0-based line and UTF-16 character, as LSP defines it. */
export interface LspPosition {
  line: number;
  character: number;
}

export interface LspLocation {
  uri: string;
  range: { start: LspPosition; end: LspPosition };
}

export class LspTimeoutError extends Error {}

interface Pending {
  resolve(value: unknown): void;
  reject(error: Error): void;
  timer: ReturnType<typeof setTimeout>;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const HEADER_END = encoder.encode("\r\n\r\n");

function indexOf(haystack: Uint8Array, needle: Uint8Array, from = 0): number {
  outer: for (let i = from; i <= haystack.length - needle.length; i++) {
    for (let j = 0; j < needle.length; j++) if (haystack[i + j] !== needle[j]) continue outer;
    return i;
  }
  return -1;
}

/**
 * A minimal JSON-RPC client for a language server over stdio (Content-Length framing). One process per
 * client; every request has a timeout, and a timeout kills the server, since a server that stopped
 * answering one request will not answer the next.
 */
export class LspClient {
  private readonly proc: Subprocess<"pipe", "pipe", "ignore">;
  private readonly pending = new Map<number, Pending>();
  private nextId = 1;
  private buffer: Uint8Array<ArrayBufferLike> = new Uint8Array(0);
  private dead: Error | null = null;
  /** Requests sent, including initialize and shutdown. */
  requests = 0;

  constructor(
    command: readonly string[],
    cwd: string,
    private readonly timeoutMs: number,
  ) {
    this.proc = Bun.spawn([...command], { cwd, stdin: "pipe", stdout: "pipe", stderr: "ignore" });
    void this.read();
    void this.proc.exited.then((code) => this.fail(new Error(`language server exited with code ${code}`)));
  }

  private async read(): Promise<void> {
    const reader = this.proc.stdout.getReader();
    for (;;) {
      let chunk: Awaited<ReturnType<typeof reader.read>>;
      try {
        chunk = await reader.read();
      } catch {
        return;
      }
      if (chunk.done) return;
      const merged = new Uint8Array(this.buffer.length + chunk.value.length);
      merged.set(this.buffer);
      merged.set(chunk.value, this.buffer.length);
      this.buffer = merged;
      this.drain();
    }
  }

  private drain(): void {
    for (;;) {
      const end = indexOf(this.buffer, HEADER_END);
      if (end < 0) return;
      const header = decoder.decode(this.buffer.subarray(0, end));
      const length = Number(/content-length:\s*(\d+)/i.exec(header)?.[1] ?? NaN);
      if (!Number.isFinite(length)) {
        this.fail(new Error("language server sent a frame without Content-Length"));
        return;
      }
      const start = end + HEADER_END.length;
      if (this.buffer.length < start + length) return;
      const body = decoder.decode(this.buffer.subarray(start, start + length));
      this.buffer = this.buffer.slice(start + length);
      let msg: { id?: number | string; method?: string; result?: unknown; error?: { message?: string } };
      try {
        msg = JSON.parse(body);
      } catch {
        continue;
      }
      if (msg.method !== undefined && msg.id !== undefined) {
        // a request from the server (workspace/configuration, window/workDoneProgress/create): answer with null
        this.send({ jsonrpc: "2.0", id: msg.id, result: null });
        continue;
      }
      if (typeof msg.id !== "number") continue;
      const p = this.pending.get(msg.id);
      if (!p) continue;
      this.pending.delete(msg.id);
      clearTimeout(p.timer);
      if (msg.error) p.reject(new Error(msg.error.message ?? "language server error"));
      else p.resolve(msg.result ?? null);
    }
  }

  private send(message: unknown): void {
    if (this.dead) return;
    const body = encoder.encode(JSON.stringify(message));
    this.proc.stdin.write(encoder.encode(`Content-Length: ${body.length}\r\n\r\n`));
    this.proc.stdin.write(body);
    void this.proc.stdin.flush();
  }

  private fail(error: Error): void {
    if (this.dead) return;
    this.dead = error;
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.reject(error);
    }
    this.pending.clear();
  }

  request<T>(method: string, params: unknown): Promise<T> {
    if (this.dead) return Promise.reject(this.dead);
    const id = this.nextId++;
    this.requests++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        const error = new LspTimeoutError(`${method} timed out after ${this.timeoutMs} ms`);
        this.kill(error);
        reject(error);
      }, this.timeoutMs);
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, timer });
      this.send({ jsonrpc: "2.0", id, method, params });
    });
  }

  notify(method: string, params: unknown): void {
    this.send({ jsonrpc: "2.0", method, params });
  }

  async initialize(rootUri: string): Promise<void> {
    await this.request("initialize", {
      processId: process.pid,
      rootUri,
      workspaceFolders: [{ uri: rootUri, name: "root" }],
      capabilities: {
        textDocument: { definition: { linkSupport: false }, references: {}, synchronization: { didSave: false } },
        workspace: { workspaceFolders: true, configuration: false },
      },
    });
    this.notify("initialized", {});
  }

  didOpen(uri: string, languageId: string, text: string): void {
    this.notify("textDocument/didOpen", { textDocument: { uri, languageId, version: 1, text } });
  }

  async definition(uri: string, position: LspPosition): Promise<LspLocation[]> {
    return locations(await this.request<unknown>("textDocument/definition", { textDocument: { uri }, position }));
  }

  async references(uri: string, position: LspPosition, includeDeclaration = false): Promise<LspLocation[]> {
    return locations(await this.request<unknown>("textDocument/references", { textDocument: { uri }, position, context: { includeDeclaration } }));
  }

  /** shutdown and exit, then kill the process if it is still running. */
  async close(): Promise<void> {
    if (!this.dead) {
      try {
        await this.request("shutdown", null);
        this.notify("exit", null);
      } catch {
        // killed below
      }
    }
    const exited = await Promise.race([this.proc.exited.then(() => true), Bun.sleep(Math.min(this.timeoutMs, 2000)).then(() => false)]);
    if (!exited) this.kill(new Error("language server did not exit"));
  }

  kill(error: Error): void {
    this.fail(error);
    this.proc.kill("SIGKILL");
  }

  get pid(): number {
    return this.proc.pid;
  }
}

/** Location | Location[] | LocationLink[] | null as plain locations. */
function locations(result: unknown): LspLocation[] {
  const list = Array.isArray(result) ? result : result ? [result] : [];
  const out: LspLocation[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const o = item as { uri?: string; range?: LspLocation["range"]; targetUri?: string; targetSelectionRange?: LspLocation["range"] };
    if (typeof o.uri === "string" && o.range) out.push({ uri: o.uri, range: o.range });
    else if (typeof o.targetUri === "string" && o.targetSelectionRange) out.push({ uri: o.targetUri, range: o.targetSelectionRange });
  }
  return out;
}
