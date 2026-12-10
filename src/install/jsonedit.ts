/**
 * Surgical edits of JSON and comment-free JSONC files: set or remove one member at a key path and leave
 * every other byte of the file as it was. Files with comments are refused by the caller (hasComments).
 */

interface Member {
  key: string;
  keyStart: number;
  value: Value;
}

type Value = { kind: "object"; start: number; end: number; members: Member[] } | { kind: "other"; start: number; end: number };

export class JsonEditError extends Error {}

class Parser {
  pos = 0;
  comments = false;
  constructor(readonly text: string) {}

  fail(what: string): never {
    throw new JsonEditError(`invalid JSON at offset ${this.pos}: ${what}`);
  }

  skip(): void {
    const t = this.text;
    for (;;) {
      while (this.pos < t.length && /\s/.test(t[this.pos]!)) this.pos++;
      if (t.startsWith("//", this.pos)) {
        this.comments = true;
        const nl = t.indexOf("\n", this.pos);
        this.pos = nl === -1 ? t.length : nl;
      } else if (t.startsWith("/*", this.pos)) {
        this.comments = true;
        const close = t.indexOf("*/", this.pos + 2);
        if (close === -1) this.fail("unterminated comment");
        this.pos = close + 2;
      } else return;
    }
  }

  string(): string {
    const start = this.pos;
    this.pos++;
    while (this.pos < this.text.length && this.text[this.pos] !== '"') this.pos += this.text[this.pos] === "\\" ? 2 : 1;
    if (this.pos >= this.text.length) this.fail("unterminated string");
    this.pos++;
    return JSON.parse(this.text.slice(start, this.pos)) as string;
  }

  value(): Value {
    this.skip();
    const start = this.pos;
    const c = this.text[this.pos];
    if (c === "{") {
      this.pos++;
      const members: Member[] = [];
      for (;;) {
        this.skip();
        if (this.text[this.pos] === "}") break;
        if (this.text[this.pos] !== '"') this.fail("expected a key");
        const keyStart = this.pos;
        const key = this.string();
        this.skip();
        if (this.text[this.pos] !== ":") this.fail("expected ':'");
        this.pos++;
        members.push({ key, keyStart, value: this.value() });
        this.skip();
        if (this.text[this.pos] === ",") this.pos++;
        else if (this.text[this.pos] !== "}") this.fail("expected ',' or '}'");
      }
      this.pos++;
      return { kind: "object", start, end: this.pos, members };
    }
    if (c === "[") {
      this.pos++;
      for (;;) {
        this.skip();
        if (this.text[this.pos] === "]") break;
        this.value();
        this.skip();
        if (this.text[this.pos] === ",") this.pos++;
        else if (this.text[this.pos] !== "]") this.fail("expected ',' or ']'");
      }
      this.pos++;
      return { kind: "other", start, end: this.pos };
    }
    if (c === '"') {
      this.string();
      return { kind: "other", start, end: this.pos };
    }
    const m = /^(?:true|false|null|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/.exec(this.text.slice(this.pos, this.pos + 64));
    if (!m) this.fail("unexpected character");
    this.pos += m[0].length;
    return { kind: "other", start, end: this.pos };
  }
}

function parse(text: string): { root: Value; comments: boolean } {
  const p = new Parser(text);
  const root = p.value();
  p.skip();
  if (p.pos !== text.length) p.fail("trailing content");
  return { root, comments: p.comments };
}

/** True when the JSON(C) text has // or /* comments. Throws JsonEditError on invalid JSON(C). */
export function hasComments(text: string): boolean {
  return parse(text).comments;
}

/** The value at path in a JSON(C) text, or undefined. */
export function getPath(text: string, path: readonly string[]): unknown {
  let v = parse(text).root;
  for (const key of path) {
    if (v.kind !== "object") return undefined;
    const m = v.members.find((x) => x.key === key);
    if (!m) return undefined;
    v = m.value;
  }
  return Bun.JSONC.parse(text.slice(v.start, v.end));
}

function lineIndent(text: string, pos: number): string {
  const lineStart = text.lastIndexOf("\n", pos - 1) + 1;
  return /^[ \t]*/.exec(text.slice(lineStart))![0];
}

/** The smallest indentation of an indented line, else two spaces. */
function indentUnit(text: string): string {
  let unit: string | undefined;
  for (const m of text.matchAll(/\n([ \t]+)\S/g)) if (unit === undefined || m[1]!.length < unit.length) unit = m[1]!;
  return unit ?? "  ";
}

function serialize(value: unknown, unit: string, indent: string): string {
  return JSON.stringify(value, null, unit).split("\n").join(`\n${indent}`);
}

function rootObject(text: string): Extract<Value, { kind: "object" }> {
  const { root } = parse(text);
  if (root.kind !== "object") throw new JsonEditError("the top level is not an object");
  return root;
}

/** Sets the member at path to value (creating missing parent objects); other bytes are kept. */
export function setPath(text: string, path: readonly string[], value: unknown): string {
  const unit = indentUnit(text);
  let node = rootObject(text);
  for (let i = 0; i < path.length; i++) {
    const key = path[i]!;
    const member = node.members.find((m) => m.key === key);
    if (member && i === path.length - 1) {
      const indent = lineIndent(text, member.keyStart);
      return text.slice(0, member.value.start) + serialize(value, unit, indent) + text.slice(member.value.end);
    }
    if (!member) {
      let nested: unknown = value;
      for (const k of path.slice(i + 1).reverse()) nested = { [k]: nested };
      const last = node.members.at(-1);
      if (last) {
        const indent = lineIndent(text, last.keyStart);
        return `${text.slice(0, last.value.end)},\n${indent}${JSON.stringify(key)}: ${serialize(nested, unit, indent)}${text.slice(last.value.end)}`;
      }
      const outer = lineIndent(text, node.start);
      const indent = outer + unit;
      return `${text.slice(0, node.start)}{\n${indent}${JSON.stringify(key)}: ${serialize(nested, unit, indent)}\n${outer}}${text.slice(node.end)}`;
    }
    if (member.value.kind !== "object") throw new JsonEditError(`"${path.slice(0, i + 1).join(".")}" is not an object`);
    node = member.value;
  }
  throw new JsonEditError("empty key path");
}

/**
 * Removes the member at path, then every parent on the path that the removal left empty. Returns the text
 * unchanged when the member does not exist.
 */
export function removePath(text: string, path: readonly string[]): string {
  for (let depth = path.length; depth > 0; depth--) {
    const chain: Extract<Value, { kind: "object" }>[] = [rootObject(text)];
    let member: Member | undefined;
    for (let i = 0; i < depth; i++) {
      member = chain[i]!.members.find((m) => m.key === path[i]);
      if (!member) return text;
      if (i < depth - 1) {
        if (member.value.kind !== "object") return text;
        chain.push(member.value);
      }
    }
    if (depth < path.length && (member!.value.kind !== "object" || member!.value.members.length > 0)) return text;
    const parent = chain[depth - 1]!;
    const k = parent.members.indexOf(member!);
    if (parent.members.length === 1) text = `${text.slice(0, parent.start)}{}${text.slice(parent.end)}`;
    else if (k > 0) text = text.slice(0, parent.members[k - 1]!.value.end) + text.slice(member!.value.end);
    else text = text.slice(0, member!.keyStart) + text.slice(parent.members[1]!.keyStart);
  }
  return text;
}

/** True when the text is an object without members. */
export function isEmptyObject(text: string): boolean {
  return rootObject(text).members.length === 0;
}
