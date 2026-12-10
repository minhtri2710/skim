import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parse } from "yaml";
import { z } from "zod";

export const TRIAGE_FILE = ".skim-triage.yaml";
export const TRIAGE_STATUSES = ["false-positive", "accepted-risk", "wont-fix", "fixed"] as const;
export type TriageStatus = (typeof TRIAGE_STATUSES)[number];

const EntrySchema = z.strictObject({
  id: z.string().regex(/^[0-9a-f]{64}$/, "a full skim finding id (64 hex digits)"),
  status: z.enum(TRIAGE_STATUSES),
  note: z.string(),
  by: z.string().optional(),
});
export type TriageEntry = z.infer<typeof EntrySchema>;

const FileSchema = z.array(EntrySchema).nullable();

/** Triage decisions by finding id from <root>/.skim-triage.yaml; none without the file. */
export function loadTriage(root: string): Map<string, TriageEntry> {
  const path = join(root, TRIAGE_FILE);
  if (!existsSync(path)) return new Map();
  const parsed = FileSchema.safeParse(parse(readFileSync(path, "utf8")));
  if (!parsed.success) {
    const issues = parsed.error.issues.map((i) => `${i.path.join(".") || "(root)"}: ${i.message}`).join("; ");
    throw new Error(`invalid ${TRIAGE_FILE}: ${issues}`);
  }
  const out = new Map<string, TriageEntry>();
  for (const e of parsed.data ?? []) {
    if (out.has(e.id)) throw new Error(`invalid ${TRIAGE_FILE}: finding ${e.id} is listed twice`);
    out.set(e.id, e);
  }
  return out;
}

/** The file text: a header and the entries by id, strings JSON-quoted (valid YAML), so a load and save is a no-op. */
export function serializeTriage(entries: Iterable<TriageEntry>): string {
  const sorted = [...entries].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const lines = ["# Triage decisions on skim findings, written by `skim triage <id> <status>`. Ids are skim finding ids.", ""];
  for (const e of sorted) {
    lines.push(`- id: ${e.id}`, `  status: ${e.status}`, `  note: ${JSON.stringify(e.note)}`);
    if (e.by !== undefined) lines.push(`  by: ${JSON.stringify(e.by)}`);
  }
  return `${lines.join("\n")}\n`;
}

export function saveTriage(root: string, entries: Iterable<TriageEntry>): void {
  writeFileSync(join(root, TRIAGE_FILE), serializeTriage(entries));
}
