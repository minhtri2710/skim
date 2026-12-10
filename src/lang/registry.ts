/** Languages skim records for indexed files. */
export type Language = "typescript" | "javascript";

const BY_EXTENSION: Record<string, Language> = {
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
};

/** Language of a path by its extension, or null when skim does not analyze it. */
export function languageOf(path: string): Language | null {
  const dot = path.lastIndexOf(".");
  return dot < 0 ? null : (BY_EXTENSION[path.slice(dot + 1)] ?? null);
}
