import { sha256 } from "../model.ts";

interface MerkleInput {
  /** File path -> content hash. */
  contentHashes: ReadonlyMap<string, string>;
  /** File path -> project files it imports. */
  imports: ReadonlyMap<string, readonly string[]>;
  /** Folded into every hash: anything outside the file graph that changes extraction results. */
  salt: string;
}

/** Strongly connected components in dependency-first order (iterative Tarjan over sorted nodes and edges). Edge targets must be nodes. */
export function stronglyConnectedComponents(nodes: readonly string[], edges: ReadonlyMap<string, readonly string[]>): string[][] {
  const index = new Map<string, number>();
  const low = new Map<string, number>();
  const onStack = new Set<string>();
  const stack: string[] = [];
  const out: string[][] = [];
  let next = 0;
  const succ = (n: string): readonly string[] => {
    const list = edges.get(n) ?? [];
    for (let i = 1; i < list.length; i++) if (list[i - 1]! > list[i]!) return [...list].sort();
    return list;
  };

  for (const root of [...nodes].sort()) {
    if (index.has(root)) continue;
    const work: { node: string; children: readonly string[]; i: number }[] = [];
    const enter = (n: string) => {
      index.set(n, next);
      low.set(n, next);
      next++;
      stack.push(n);
      onStack.add(n);
      work.push({ node: n, children: succ(n), i: 0 });
    };
    enter(root);
    while (work.length > 0) {
      const frame = work[work.length - 1]!;
      if (frame.i < frame.children.length) {
        const child = frame.children[frame.i++]!;
        if (!index.has(child)) enter(child);
        else if (onStack.has(child)) low.set(frame.node, Math.min(low.get(frame.node)!, index.get(child)!));
        continue;
      }
      work.pop();
      const parent = work[work.length - 1];
      if (parent) low.set(parent.node, Math.min(low.get(parent.node)!, low.get(frame.node)!));
      if (low.get(frame.node) === index.get(frame.node)) {
        const scc: string[] = [];
        let member: string;
        do {
          member = stack.pop()!;
          onStack.delete(member);
          scc.push(member);
        } while (member !== frame.node);
        out.push(scc.sort());
      }
    }
  }
  return out;
}

/**
 * Merkle hash per file: the hash of its import SCC, computed dependencies first as
 * sha256(salt, sorted "path:contentHash" of members, sorted hashes of the SCCs it imports).
 */
export function merkleHashes(input: MerkleInput): Map<string, string> {
  const files = [...input.contentHashes.keys()].sort();
  const edges = new Map<string, readonly string[]>();
  for (const f of files) {
    const deps = input.imports.get(f) ?? [];
    edges.set(f, deps.every((d) => input.contentHashes.has(d)) ? deps : deps.filter((d) => input.contentHashes.has(d)));
  }
  const sccOf = new Map<string, number>();
  const hashes: string[] = [];
  for (const scc of stronglyConnectedComponents(files, edges)) {
    const id = hashes.length;
    for (const m of scc) sccOf.set(m, id);
    const members = scc.map((m) => `${m}:${input.contentHashes.get(m)}`);
    const deps = new Set<string>();
    for (const m of scc) {
      for (const d of edges.get(m)!) {
        const dep = sccOf.get(d)!;
        if (dep !== id) deps.add(hashes[dep]!);
      }
    }
    hashes.push(sha256(JSON.stringify([input.salt, members, [...deps].sort()])));
  }
  return new Map(files.map((f) => [f, hashes[sccOf.get(f)!]!]));
}
