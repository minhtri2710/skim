/** Languages skim records for indexed files. */
export const LANGUAGES = [
  "typescript",
  "javascript",
  "python",
  "go",
  "java",
  "rust",
  "ruby",
  "php",
  "csharp",
  "cpp",
  "c",
  "bash",
  "css",
  "kotlin",
  "swift",
  "scala",
  "lua",
  "dart",
  "elixir",
  "perl",
  "sql",
] as const;
export type Language = (typeof LANGUAGES)[number];

/** Languages whose decorators or annotations skim reads (custom decorator entry points are limited to these). */
export const DECORATOR_LANGUAGES: readonly Language[] = ["typescript", "javascript", "python", "java"];

/** Languages analyzed with tree-sitter (provenance "syntax"); TS/JS use the compiler (provenance "type"). */
export type SyntaxLanguage = "python" | "go" | "java" | "rust" | "ruby" | "php" | "csharp" | "cpp" | "c" | "bash" | "kotlin" | "swift" | "scala" | "dart" | "elixir" | "lua";

const BY_EXTENSION: Record<string, Language> = {
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  py: "python",
  pyi: "python",
  go: "go",
  java: "java",
  rs: "rust",
  rb: "ruby",
  php: "php",
  cs: "csharp",
  cpp: "cpp",
  cc: "cpp",
  cxx: "cpp",
  hpp: "cpp",
  hh: "cpp",
  hxx: "cpp",
  c: "c",
  h: "c",
  sh: "bash",
  bash: "bash",
  css: "css",
  scss: "css",
  kt: "kotlin",
  kts: "kotlin",
  swift: "swift",
  scala: "scala",
  lua: "lua",
  dart: "dart",
  ex: "elixir",
  exs: "elixir",
  pl: "perl",
  pm: "perl",
  sql: "sql",
};

const SYNTAX: ReadonlySet<Language> = new Set<SyntaxLanguage>(["python", "go", "java", "rust", "ruby", "php", "csharp", "cpp", "c", "bash", "kotlin", "swift", "scala", "dart", "elixir", "lua"]);

/** Language of a path by its extension, or null when skim does not record it. */
export function languageOf(path: string): Language | null {
  const slash = path.lastIndexOf("/");
  const dot = path.lastIndexOf(".");
  return dot <= slash + 1 ? null : (BY_EXTENSION[path.slice(dot + 1).toLowerCase()] ?? null);
}

/** True for the languages the TypeScript compiler analyzes. */
export function isTypeScriptFamily(lang: Language | null): boolean {
  return lang === "typescript" || lang === "javascript";
}

export function isSyntaxLanguage(lang: Language | null): lang is SyntaxLanguage {
  return lang !== null && SYNTAX.has(lang);
}

/** How deep skim analyzes a language: types (compiler), syntax (tree-sitter), or none (recorded with language and hash only). */
export function depthOf(lang: Language): "types" | "syntax" | "none" {
  return isTypeScriptFamily(lang) ? "types" : isSyntaxLanguage(lang) ? "syntax" : "none";
}
