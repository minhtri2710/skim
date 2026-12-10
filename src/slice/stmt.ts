/**
 * Statement-level analysis inside one symbol, independent of the parser: the backward slice of a call site, the
 * conditions that decide whether it runs, and the flow map. Adapters (stmt-ts.ts for the TypeScript compiler,
 * stmt-syntax.ts for tree-sitter languages) reduce a symbol's code to a Unit; everything below reads only the Unit.
 */

/** A variable read. key: the binding inside the unit; null: bound outside it (an input); undefined: unknown. */
export interface Ref {
  key: string | null | undefined;
  name: string;
  /** Access text for flow maps: "req.body.items". */
  access: string;
}

/** Offsets into Unit.text, end exclusive. */
export interface Span {
  start: number;
  end: number;
}

export interface Write extends Span {
  key: string;
  name: string;
  /** param: a parameter; decl: a declaration (always reaches later reads); assign: an assignment, increment or mutating call; loop: a loop variable. */
  kind: "param" | "decl" | "assign" | "loop";
  /** Offset of the write itself, for "before the sink". */
  at: number;
  /** Values flowing into the variable. */
  reads: Ref[];
  /** Conditional expressions around the write inside its statement, outermost first. */
  controls?: Header[];
}

/** A condition inside an expression or a case label: the span shown and the values it reads. */
export interface Header extends Span {
  reads: Ref[];
}

export interface Call extends Span {
  /** 1-based column of the start, as facts record call sites. */
  col: number;
  text: string;
  /** Callee text for flow maps: "pool.query", "new URL". */
  callee: string;
  /** Every value the call reads, its callee root and nested closures included. */
  reads: Ref[];
  /** Conditional expressions around the call inside its statement, outermost first. */
  controls: Header[];
}

/**
 * controlled: runs only when the statement's header allows it (if/else, loop body, case, try block);
 * free: runs regardless (catch, finally, a with body); closure: a nested function's body, run later.
 */
export interface Branch {
  role: "controlled" | "free" | "closure";
  stmts: Stmt[];
  /** A case label deciding this branch. */
  label?: Header;
  /** Bindings the branch introduces: closure parameters, the caught exception. */
  params: Write[];
  /** Closures: conditional expressions around the function expression, outermost first. */
  controls?: Header[];
}

export type StmtKind = "action" | "decision" | "loop" | "try" | "return" | "throw" | "jump" | "hidden";

export interface Stmt extends Span {
  /** hidden: declarations without control flow (nested functions, classes, imports); flow maps skip them. */
  kind: StmtKind;
  /** An if statement (else-if chains nest in the else branch): an early exit in a branch guards later statements. */
  isIf?: true;
  /** End of the header (condition, loop head) for compound statements; end otherwise. */
  headerEnd: number;
  /** End of the span shown when the statement is a condition of a slice, when it differs from headerEnd (do-while: the whole loop). */
  controlEnd?: number;
  /** Values read by the header of a compound statement, by the whole statement otherwise (closures included). */
  reads: Ref[];
  /** Writes in the header or simple statement, not in branches. */
  writes: Write[];
  /** Calls in the header or simple statement, not in branches. */
  calls: Call[];
  branches: Branch[];
}

export interface Unit {
  text: string;
  /** Function header (signature) when the unit is a function. */
  entry: Span | null;
  params: Write[];
  body: Stmt[];
}

type SliceReason = "sink" | "data" | "param" | "control" | "guard";


interface SliceLine {
  startLine: number;
  endLine: number;
  reason: SliceReason;
  text: string;
}

export interface IntraSlice {
  /** Call site the slice is computed for. */
  sink: { startLine: number; endLine: number; text: string };
  /** Sorted by line; one entry per contributing statement or header. */
  lines: SliceLine[];
  /** Names the slice reads from outside the symbol (closures, module scope, imports), sorted. */
  inputs: string[];
}

export interface Condition {
  /** "control": an enclosing condition; "guard": an earlier if that returns or throws. */
  kind: "control" | "guard";
  startLine: number;
  endLine: number;
  text: string;
  /** Statements the condition depends on, including the condition itself. */
  deps: SliceLine[];
}

type FlowKind = "entry" | "decision" | "loop" | "try" | "action" | "return" | "throw";

export interface FlowNode {
  kind: FlowKind;
  startLine: number;
  endLine: number;
  /** Nesting depth below the entry node. */
  depth: number;
  label: string;
  reads: string[];
  writes: string[];
  calls: string[];
}

const MAX_TEXT = 160;
const MAX_LABEL = 80;

function flat(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}

function uniqueSorted(xs: string[]): string[] {
  return [...new Set(xs)].sort();
}

/** A condition on the way from the unit to a statement: a compound statement's header, a case label or a conditional expression. */
interface Control {
  key: object;
  start: number;
  end: number;
  reads: Ref[];
  loop: boolean;
  /** End of the controlled statement, for loops. */
  stmtEnd: number;
}

interface Seed {
  key: object;
  start: number;
  end: number;
  reason: SliceReason;
  reads: Ref[];
  controls: Control[];
}

interface Place {
  /** Enclosing (statement, branch) pairs, outermost first. */
  path: { stmt: Stmt; branch: Branch }[];
  /** The statement list holding the statement. */
  siblings: Stmt[];
}

/** One unit with its indexes: statement places, every write and every call. */
export class Statements {
  private readonly lineStarts: number[] = [0];
  private readonly places = new Map<Stmt, Place>();
  private readonly owners = new Map<Write, Stmt | null>();
  private readonly writes: Write[] = [];
  private readonly calls: { call: Call; stmt: Stmt }[] = [];

  constructor(readonly unit: Unit) {
    for (let i = 0; i < unit.text.length; i++) if (unit.text.charCodeAt(i) === 10) this.lineStarts.push(i + 1);
    for (const p of unit.params) this.addWrite(p, null);
    this.index(unit.body, []);
    this.calls.sort((a, b) => a.call.start - b.call.start || b.call.end - a.call.end);
  }

  private addWrite(w: Write, owner: Stmt | null): void {
    this.writes.push(w);
    this.owners.set(w, owner);
  }

  private index(stmts: Stmt[], path: Place["path"]): void {
    for (const s of stmts) {
      this.places.set(s, { path, siblings: stmts });
      for (const w of s.writes) this.addWrite(w, s);
      for (const call of s.calls) this.calls.push({ call, stmt: s });
      for (const b of s.branches) {
        for (const w of b.params) this.addWrite(w, s);
        this.index(b.stmts, [...path, { stmt: s, branch: b }]);
      }
    }
  }

  line(offset: number): number {
    let lo = 0;
    let hi = this.lineStarts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (this.lineStarts[mid]! <= offset) lo = mid;
      else hi = mid - 1;
    }
    return lo + 1;
  }

  /** Whole lines from the line of start to the line of end. */
  private lineText(start: number, end: number): string {
    const from = this.lineStarts[this.line(start) - 1]!;
    const next = this.lineStarts[this.line(end)];
    return this.unit.text.slice(from, next === undefined ? this.unit.text.length : next - 1);
  }

  /** Calls starting on a line, outermost first; with a column, the call starting there. */
  callsAt(line: number, col?: number): Call[] {
    return this.calls.map((c) => c.call).filter((c) => this.line(c.start) === line && (col === undefined || c.col === col));
  }

  private stmtOf(call: Call): Stmt {
    return this.calls.find((c) => c.call === call)!.stmt;
  }

  // ---------------------------------------------------------------- control

  private stmtControl(s: Stmt): Control {
    return { key: s, start: s.start, end: s.controlEnd ?? s.headerEnd, reads: s.reads, loop: s.kind === "loop", stmtEnd: s.end };
  }

  /** Conditions deciding whether a statement runs, innermost first. */
  private controlsOf(s: Stmt): Control[] {
    const out: Control[] = [];
    const path = this.places.get(s)!.path;
    for (let i = path.length - 1; i >= 0; i--) {
      const { stmt, branch } = path[i]!;
      if (branch.role === "closure") out.push(...Statements.headers(branch.controls));
      if (branch.role !== "controlled") continue;
      if (branch.label) out.push({ key: branch.label, start: branch.label.start, end: branch.label.end, reads: branch.label.reads, loop: false, stmtEnd: branch.label.end });
      out.push(this.stmtControl(stmt));
    }
    return out;
  }

  private static headers(hs: readonly Header[] | undefined): Control[] {
    return [...(hs ?? [])].reverse().map((h) => ({ key: h, start: h.start, end: h.end, reads: h.reads, loop: false, stmtEnd: h.end }));
  }

  private callControls(call: Call): Control[] {
    return [...Statements.headers(call.controls), ...this.controlsOf(this.stmtOf(call))];
  }

  private static exits(b: Branch | undefined): boolean {
    const last = b?.stmts[b.stmts.length - 1];
    return last !== undefined && (last.kind === "return" || last.kind === "throw" || last.kind === "jump");
  }

  /** Earlier statements in the enclosing statement lists that may exit before the statement runs: if (c) return/throw. */
  private guardsBefore(s: Stmt): Stmt[] {
    const out: Stmt[] = [];
    let current = s;
    for (;;) {
      const place = this.places.get(current)!;
      for (const sib of place.siblings) {
        if (sib === current) break;
        if (sib.isIf && sib.branches.some((b) => b.role === "controlled" && Statements.exits(b))) out.push(sib);
      }
      const parent = place.path[place.path.length - 1];
      if (!parent) return out;
      current = parent.stmt;
    }
  }

  private static exitStatement(g: Stmt): Stmt {
    const b = g.branches.find((x) => x.role === "controlled" && Statements.exits(x))!;
    return b.stmts[b.stmts.length - 1]!;
  }

  // ---------------------------------------------------------------- slices

  /** Def-use closure of the seeds, for values as they are when the sink runs. */
  private backward(sink: Call, seeds: readonly Seed[]): { lines: SliceLine[]; inputs: string[] } {
    const lines = new Map<string, SliceLine>();
    const add = (start: number, end: number, reason: SliceReason) => {
      const startLine = this.line(start);
      const endLine = this.line(end);
      const key = `${startLine}-${endLine}`;
      const existing = lines.get(key);
      // a line keeps its first reason other than data; a line that writes a value stays data under a condition on the same line
      if (existing && (existing.reason !== "data" || reason === "control")) return;
      lines.set(key, { startLine, endLine, reason, text: flat(this.lineText(start, end), MAX_TEXT) });
    };
    const loopsAroundSink = this.callControls(sink).filter((c) => c.loop);
    const inputs = new Set<string>();
    const seenKeys = new Set<string>();
    const seen = new Set<object>();
    const work: Ref[] = [];

    const include = (key: object, start: number, end: number, reason: SliceReason, reads: Ref[], controls: Control[]) => {
      if (seen.has(key)) return;
      seen.add(key);
      add(start, end, reason);
      work.push(...reads);
      controls.forEach((c, i) => include(c.key, c.start, c.end, "control", c.reads, controls.slice(i + 1)));
    };
    for (const s of seeds) include(s.key, s.start, s.end, s.reason, s.reads, s.controls);

    while (work.length > 0) {
      const ref = work.pop()!;
      if (ref.key === undefined) continue;
      if (ref.key === null) {
        inputs.add(ref.name);
        continue;
      }
      if (seenKeys.has(ref.key)) continue;
      seenKeys.add(ref.key);
      for (const w of this.writes) {
        if (w.key !== ref.key) continue;
        const owner = this.owners.get(w)!;
        const controls = [...Statements.headers(w.controls), ...(owner ? this.controlsOf(owner) : [])];
        if (w.kind === "assign") {
          const before = w.at < sink.start;
          const inLoop = loopsAroundSink.some((l) => l.start <= w.at && w.at < l.stmtEnd);
          if (!before && !inLoop) continue;
        }
        const reason: SliceReason = w.kind === "param" ? "param" : w.kind === "loop" ? "control" : "data";
        include(w, w.start, w.end, reason, w.reads, controls);
      }
    }
    return {
      lines: [...lines.values()].sort((a, b) => a.startLine - b.startLine || a.endLine - b.endLine),
      inputs: [...inputs].sort(),
    };
  }

  /** Backward slice of a call site: data dependences, parameters, enclosing conditions and early-exit guards. */
  intraSlice(sink: Call): IntraSlice {
    const seeds: Seed[] = [{ key: sink, start: sink.start, end: sink.end, reason: "sink", reads: sink.reads, controls: this.callControls(sink) }];
    for (const g of this.guardsBefore(this.stmtOf(sink))) {
      const exit = Statements.exitStatement(g);
      seeds.push(
        { key: g, start: g.start, end: g.headerEnd, reason: "guard", reads: g.reads, controls: this.controlsOf(g) },
        { key: exit, start: exit.start, end: exit.headerEnd, reason: "guard", reads: [], controls: this.controlsOf(exit) },
      );
    }
    const { lines, inputs } = this.backward(sink, seeds);
    return {
      sink: { startLine: this.line(sink.start), endLine: this.line(sink.end), text: flat(sink.text, MAX_TEXT) },
      lines,
      inputs,
    };
  }

  /** Conditions that decide whether the call runs, each with its own backward slice. */
  conditionsOf(sink: Call): Condition[] {
    const all = this.callControls(sink);
    const nodes = [
      ...all.map((c, i) => ({ c, kind: "control" as const, controls: all.slice(i + 1) })),
      ...this.guardsBefore(this.stmtOf(sink)).map((g) => ({ c: this.stmtControl(g), kind: "guard" as const, controls: this.controlsOf(g) })),
    ];
    return nodes
      .map(({ c, kind, controls }) => ({
        kind,
        startLine: this.line(c.start),
        endLine: this.line(c.end),
        text: flat(this.unit.text.slice(c.start, c.end), MAX_TEXT),
        deps: this.backward(sink, [{ key: c.key, start: c.start, end: c.end, reason: kind, reads: c.reads, controls }]).lines,
      }))
      .sort((a, b) => a.startLine - b.startLine);
  }

  // ---------------------------------------------------------------- flow map

  /** Per-statement flow nodes: entry, decisions, loops, actions and exits with their reads, writes and calls. */
  flowMap(): FlowNode[] {
    const nodes: FlowNode[] = [];
    const { unit } = this;
    if (unit.entry) {
      nodes.push({
        kind: "entry",
        startLine: this.line(unit.entry.start),
        endLine: this.line(unit.entry.end),
        depth: 0,
        label: flat(unit.text.slice(unit.entry.start, unit.entry.end), MAX_LABEL),
        reads: [],
        writes: unit.params.map((p) => p.name),
        calls: [],
      });
    }
    const walk = (stmts: Stmt[], depth: number): void => {
      for (const s of stmts) {
        if (s.kind === "hidden") continue;
        const closures = s.branches.filter((b) => b.role === "closure");
        // bindings of nested functions are theirs, not the statement's
        const local = new Set<string>();
        const assigns: Write[] = [];
        const closureCalls: Call[] = [];
        const collect = (bs: Branch[]) => {
          for (const b of bs) {
            for (const p of b.params) local.add(p.key);
            for (const c of b.stmts) {
              for (const w of c.writes) {
                if (w.kind === "assign") assigns.push(w);
                else local.add(w.key);
              }
              closureCalls.push(...c.calls);
              collect(c.branches);
            }
          }
        };
        collect(closures);
        const kind: FlowKind = s.kind === "jump" ? "action" : (s.kind as FlowKind);
        const writes = kind === "action" ? [...s.writes, ...assigns.filter((w) => !local.has(w.key))] : kind === "loop" ? s.writes.filter((w) => w.kind === "loop") : [];
        nodes.push({
          kind,
          startLine: this.line(s.start),
          endLine: this.line(s.headerEnd),
          depth,
          label: flat(unit.text.slice(s.start, s.headerEnd), MAX_LABEL),
          reads: uniqueSorted(s.reads.filter((r) => r.key == null || !local.has(r.key)).map((r) => r.access)),
          // loop variables in declaration order, like parameters
          writes: kind === "loop" ? [...new Set(writes.map((w) => w.name))] : uniqueSorted(writes.map((w) => w.name)),
          calls: uniqueSorted([...s.calls, ...closureCalls].map((c) => c.callee)),
        });
        for (const b of s.branches) if (b.role !== "closure") walk(b.stmts, depth + 1);
      }
    };
    walk(unit.body, unit.entry ? 1 : 0);
    return nodes;
  }
}
