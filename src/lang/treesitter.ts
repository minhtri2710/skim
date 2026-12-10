import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { Language, Parser, Query, type Tree } from "@vscode/tree-sitter-wasm";
import type { SyntaxLanguage } from "./registry.ts";

const require = createRequire(import.meta.url);
/** The runtime and the grammars VS Code ships. */
const WASM_DIR = dirname(require.resolve("@vscode/tree-sitter-wasm"));
/** Grammars @vscode/tree-sitter-wasm lacks (Kotlin, Swift, Scala, Dart, Elixir), built for the same runtime ABI range. */
const EXTRA_DIR = join(dirname(require.resolve("tree-sitter-wasms/package.json")), "out");

/** C files use the C++ grammar (the package ships no C grammar; C++ parses nearly all C). */
const GRAMMAR: Record<SyntaxLanguage, { dir: string; name: string }> = {
  python: { dir: WASM_DIR, name: "python" },
  go: { dir: WASM_DIR, name: "go" },
  java: { dir: WASM_DIR, name: "java" },
  rust: { dir: WASM_DIR, name: "rust" },
  ruby: { dir: WASM_DIR, name: "ruby" },
  php: { dir: WASM_DIR, name: "php" },
  csharp: { dir: WASM_DIR, name: "c-sharp" },
  cpp: { dir: WASM_DIR, name: "cpp" },
  c: { dir: WASM_DIR, name: "cpp" },
  bash: { dir: WASM_DIR, name: "bash" },
  kotlin: { dir: EXTRA_DIR, name: "kotlin" },
  swift: { dir: EXTRA_DIR, name: "swift" },
  scala: { dir: EXTRA_DIR, name: "scala" },
  dart: { dir: EXTRA_DIR, name: "dart" },
  elixir: { dir: EXTRA_DIR, name: "elixir" },
};

/** The wasm file of a language's grammar: the one place grammar files are located. */
function grammarFile(lang: SyntaxLanguage): string {
  const g = GRAMMAR[lang];
  return join(g.dir, `tree-sitter-${g.name}.wasm`);
}

let runtime: Promise<void> | undefined;
const grammars = new Map<string, Promise<Language>>();
const parsers = new Map<string, Parser>();
const queries = new Map<string, Query>();

/** Loads the runtime and a grammar once per process. */
async function grammar(lang: SyntaxLanguage): Promise<Language> {
  runtime ??= Parser.init({ locateFile: (file: string) => join(WASM_DIR, file) });
  await runtime;
  const file = grammarFile(lang);
  let loaded = grammars.get(file);
  if (!loaded) {
    loaded = Language.load(file);
    grammars.set(file, loaded);
  }
  return loaded;
}

/** Loaded grammars for synchronous parsing; load every language a run needs before parsing. */
export interface Grammars {
  parse(lang: SyntaxLanguage, text: string): Tree;
  query(lang: SyntaxLanguage, source: string): Query;
}

export async function loadGrammars(langs: Iterable<SyntaxLanguage>): Promise<Grammars> {
  const loaded = new Map<string, Language>();
  for (const lang of [...new Set(langs)].sort()) loaded.set(grammarFile(lang), await grammar(lang));
  const languageOf = (lang: SyntaxLanguage): Language => {
    const l = loaded.get(grammarFile(lang));
    if (!l) throw new Error(`grammar for ${lang} was not loaded`);
    return l;
  };
  return {
    parse(lang, text) {
      const file = grammarFile(lang);
      let parser = parsers.get(file);
      if (!parser) {
        parser = new Parser();
        parser.setLanguage(languageOf(lang));
        parsers.set(file, parser);
      }
      const tree = parser.parse(text);
      if (!tree) throw new Error(`tree-sitter could not parse a ${lang} file`);
      return tree;
    },
    query(lang, source) {
      const key = `${grammarFile(lang)}\0${source}`;
      let q = queries.get(key);
      if (!q) {
        q = new Query(languageOf(lang), source);
        queries.set(key, q);
      }
      return q;
    },
  };
}

type Manifest = { version: string };
/** Package versions of the grammars, folded into index hashes so a grammar update re-extracts every syntax file. */
export const GRAMMAR_VERSION = `${(require("@vscode/tree-sitter-wasm/package.json") as Manifest).version}+${(require("tree-sitter-wasms/package.json") as Manifest).version}`;
