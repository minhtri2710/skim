// A fake language server for tests, configured by the JSON file named in argv[2]:
// { root, log, hang, answers: { "<file basename>:<line>:<character>": [{ file, line, character }] }, references: { same } }.
// It answers textDocument/definition from answers and textDocument/references from references (paths
// relative to root), appends every method it
// receives to log, and with hang never answers a definition request.
import { appendFileSync, readFileSync } from "node:fs";
import { basename } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Answers = Record<string, { file: string; line: number; character: number }[]>;
const config: { root: string; log: string; hang?: boolean; answers: Answers; references?: Answers } = JSON.parse(
  readFileSync(process.argv[2]!, "utf8"),
);
const { answers, root, log } = config;
const hang = config.hang === true;
appendFileSync(log, `pid ${process.pid}\n`);
const encoder = new TextEncoder();
let buf = Buffer.alloc(0);

function send(msg: unknown) {
  const body = encoder.encode(JSON.stringify(msg));
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
}

function handle(msg: { id?: number; method: string; params: any }) {
  appendFileSync(log, msg.method + "\n");
  if (msg.id === undefined) {
    if (msg.method === "exit") process.exit(0);
    return;
  }
  switch (msg.method) {
    case "initialize":
      return send({ jsonrpc: "2.0", id: msg.id, result: { capabilities: { definitionProvider: true } } });
    case "textDocument/definition":
    case "textDocument/references": {
      if (hang) return;
      const file = basename(fileURLToPath(msg.params.textDocument.uri));
      const key = `${file}:${msg.params.position.line}:${msg.params.position.character}`;
      const table = msg.method === "textDocument/definition" ? answers : (config.references ?? {});
      const result = (table[key] ?? []).map((a) => ({
        uri: pathToFileURL(`${root}/${a.file}`).href,
        range: { start: { line: a.line, character: a.character }, end: { line: a.line, character: a.character + 1 } },
      }));
      return send({ jsonrpc: "2.0", id: msg.id, result });
    }
    default:
      return send({ jsonrpc: "2.0", id: msg.id, result: null });
  }
}

for await (const chunk of Bun.stdin.stream()) {
  buf = Buffer.concat([buf, Buffer.from(chunk)]);
  for (;;) {
    const end = buf.indexOf("\r\n\r\n");
    if (end < 0) break;
    const len = Number(/Content-Length: (\d+)/i.exec(buf.subarray(0, end).toString())![1]);
    if (buf.length < end + 4 + len) break;
    const body = buf.subarray(end + 4, end + 4 + len).toString();
    buf = buf.subarray(end + 4 + len);
    handle(JSON.parse(body));
  }
}
